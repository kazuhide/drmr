//! Discover standalone initialization references without resolving a media timeline.

use super::{
    InitReference, Target, normalize_kid,
    reader::{Location, Reader},
};
use crate::{
    conversion::dash::{DASH_NS, MAX_TRACKS, attribute, children, expand, one},
    inspection::{MAX_MANIFEST_BYTES, Protection, TrackKind},
    source::pyurl::urlsplit,
};
use roxmltree::{Document, Node, ParsingOptions};

const CENC_NS: &str = "urn:mpeg:cenc:2013";
const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
const XLINK_NS: &str = "http://www.w3.org/1999/xlink";
const MP4_PROTECTION: &str = "urn:mpeg:dash:mp4protection:2011";
const MAX_DECLARATIONS: usize = 64;
const MAX_KEYS: usize = 64;
const MAX_REFERENCE_BYTES: usize = 4096;
const UNSUPPORTED_MEDIA: &str = "dash-media-reference-not-supported";

pub(super) fn targets_in(bytes: &[u8], source: &Location) -> Result<Vec<Target>, &'static str> {
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err("manifest-size-limit");
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| "dash-invalid-xml")?
        .trim_start_matches('\u{feff}');
    let document = Document::parse_with_options(
        text,
        ParsingOptions {
            nodes_limit: 20_000,
            ..Default::default()
        },
    )
    .map_err(|_| "dash-invalid-xml")?;
    let mpd = document.root_element();
    let namespace = mpd.tag_name().namespace();
    if !mpd.has_tag_name("MPD")
        || !matches!(namespace, None | Some(DASH_NS))
        || mpd.attribute("type").unwrap_or("static") != "static"
    {
        return Err("dash-static-presentation-required");
    }
    let mut periods = mpd
        .descendants()
        .filter(|node| node.has_tag_name("Period") && node.tag_name().namespace() == namespace);
    let period = periods
        .next()
        .filter(|node| node.parent() == Some(mpd))
        .ok_or("dash-single-period-required")?;
    if periods.next().is_some() {
        return Err("dash-single-period-required");
    }
    // A linked scope may contain no inline Representation at all.
    if mpd.descendants().any(|node| {
        matches!(
            node.tag_name().name(),
            "MPD" | "Period" | "AdaptationSet" | "Representation"
        ) && node.tag_name().namespace() == namespace
            && has_xlink(node)
    }) {
        return Err("dash-external-scope-not-supported");
    }

    let mut targets = Vec::new();
    let mut line = 1;
    let mut offset = 0;
    for rep in mpd.descendants().filter(|node| {
        node.has_tag_name("Representation") && node.tag_name().namespace() == namespace
    }) {
        if targets.len() == MAX_TRACKS {
            return Err("dash-track-limit");
        }
        let adaptation = rep
            .parent()
            .filter(|node| {
                node.has_tag_name("AdaptationSet")
                    && node.tag_name().namespace() == namespace
                    && node.parent() == Some(period)
            })
            .ok_or("dash-representation-structure-not-supported")?;
        let scopes = [mpd, period, adaptation, rep];
        let facts = declaration(adaptation, rep)?;
        let kind = track_kind(adaptation, rep);
        let init = initialization(scopes, source);
        let start = rep.range().start;
        line += text.as_bytes()[offset..=start]
            .windows(2)
            .filter(|pair| pair[0] == b'\n' || (pair[0] == b'\r' && pair[1] != b'\n'))
            .count();
        offset = start;
        let (init, reason) = match init {
            Ok(reference) => (Some(reference), None),
            Err(reason) => (None, Some(reason)),
        };
        targets.push(Target {
            label: format!("dash-{:04}", targets.len()),
            line,
            kind,
            scheme: facts.scheme,
            kids: facts.kids,
            drms: facts.drms,
            init,
            reason,
        });
    }
    if targets.is_empty() {
        return Err("dash-no-representations");
    }
    Ok(targets)
}

fn has_xlink(node: Node<'_, '_>) -> bool {
    node.attribute((XLINK_NS, "href")).is_some()
}

fn track_kind(adaptation: Node<'_, '_>, rep: Node<'_, '_>) -> TrackKind {
    let kind = |value: &str| match value {
        "video" => TrackKind::Video,
        "audio" => TrackKind::Audio,
        "text" | "subtitle" | "application/ttml+xml" | "text/vtt" => TrackKind::Text,
        value if value.starts_with("video/") => TrackKind::Video,
        value if value.starts_with("audio/") => TrackKind::Audio,
        _ => TrackKind::Unknown,
    };
    let effective = |name| rep.attribute(name).or_else(|| adaptation.attribute(name));
    match (
        effective("contentType").map_or(TrackKind::Unknown, kind),
        effective("mimeType").map_or(TrackKind::Unknown, kind),
    ) {
        (TrackKind::Unknown, kind) | (kind, TrackKind::Unknown) => kind,
        (content, mime) if content == mime => content,
        _ => TrackKind::Unknown,
    }
}

struct Declaration {
    scheme: Option<Protection>,
    kids: Vec<String>,
    drms: Vec<String>,
}

fn declaration(adaptation: Node<'_, '_>, rep: Node<'_, '_>) -> Result<Declaration, &'static str> {
    let mut schemes = Vec::new();
    let mut key_sets = Vec::new();
    let mut key_count = 0;
    let mut drms = Vec::new();
    let elements = children(adaptation, "ContentProtection")
        .into_iter()
        .chain(children(rep, "ContentProtection"));
    for (index, element) in elements.enumerate() {
        if index == MAX_DECLARATIONS {
            return Err("dash-protection-limit");
        }
        let scheme = element.attribute("schemeIdUri").unwrap_or("");
        if has_xlink(element) || scheme.is_empty() {
            schemes.push(None);
            key_sets.push(None);
            continue;
        }
        if scheme.eq_ignore_ascii_case(MP4_PROTECTION) {
            schemes.push(element.attribute("value").and_then(protection));
        } else if let Some(id) = system_id(scheme) {
            drms.push(id);
        }
        if let Some(value) = element.attribute((CENC_NS, "default_KID")) {
            key_sets.push(key_set(value, &mut key_count)?);
        }
    }
    drms.sort_unstable();
    drms.dedup();
    Ok(Declaration {
        scheme: consistent(schemes),
        kids: consistent(key_sets).unwrap_or_default(),
        drms,
    })
}

fn consistent<T: Eq>(mut declarations: Vec<Option<T>>) -> Option<T> {
    let value = declarations.pop()?;
    if declarations.iter().all(|candidate| candidate == &value) {
        value
    } else {
        None
    }
}

fn protection(value: &str) -> Option<Protection> {
    // A four-character scheme, optionally followed by a hexadecimal version.
    if value.len() > 4 + 1 + 8 {
        return None;
    }
    let (scheme, version) = value
        .split_once(':')
        .map_or((value, None), |(scheme, version)| (scheme, Some(version)));
    if version.is_some_and(|text| {
        text.is_empty() || text.len() > 8 || !text.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) {
        return None;
    }
    match scheme {
        "cenc" => Some(Protection::Cenc),
        "cbcs" => Some(Protection::Cbcs),
        "cens" => Some(Protection::Cens),
        "cbc1" => Some(Protection::Cbc1),
        _ => None,
    }
}

fn system_id(value: &str) -> Option<String> {
    let (prefix, uuid) = value.split_at_checked(9)?;
    if prefix.eq_ignore_ascii_case("urn:uuid:") && uuid.len() == 36 {
        uuid_value(uuid)
    } else {
        None
    }
}

fn uuid_value(value: &str) -> Option<String> {
    if matches!(value.len(), 32 | 36)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
    {
        normalize_kid(value)
    } else {
        None
    }
}

fn key_set(value: &str, count: &mut usize) -> Result<Option<Vec<String>>, &'static str> {
    if value.len() > MAX_KEYS * 37 {
        return Err("dash-key-limit");
    }
    let mut keys = Vec::new();
    let mut valid = true;
    for token in value.split_ascii_whitespace() {
        *count += 1;
        if *count > MAX_KEYS {
            return Err("dash-key-limit");
        }
        match uuid_value(token) {
            Some(key) => keys.push(key),
            None => valid = false,
        }
    }
    keys.sort_unstable();
    keys.dedup();
    Ok((valid && !keys.is_empty()).then_some(keys))
}

fn initialization<'a>(
    scopes: [Node<'a, 'a>; 4],
    source: &Location,
) -> Result<InitReference, &'static str> {
    let [_, _, _, rep] = scopes;
    let mut bases = Vec::new();
    let mut templates = Vec::new();
    for scope in scopes {
        if scope.attribute((XML_NS, "base")).is_some() {
            return Err("dash-base-url-not-supported");
        }
        if let Some(base) = one(scope, "BaseURL").map_err(|error| error.0)? {
            bases.push(base_url(base)?);
        }
        let template = one(scope, "SegmentTemplate").map_err(|error| error.0)?;
        let list = one(scope, "SegmentList").map_err(|error| error.0)?;
        let indexed = one(scope, "SegmentBase").map_err(|error| error.0)?;
        if [template, list, indexed].into_iter().flatten().count() > 1 {
            return Err("dash-addressing-ambiguous");
        }
        if let Some(template) = template {
            templates.push(template);
        } else if list.is_some() || indexed.is_some() {
            templates.clear();
        }
    }
    if templates.is_empty() {
        return Err("dash-initialization-addressing-not-supported");
    }
    if templates.iter().any(|template| {
        has_xlink(*template)
            || template.attribute((XML_NS, "base")).is_some()
            || !children(*template, "Initialization").is_empty()
    }) {
        return Err("dash-initialization-addressing-not-supported");
    }
    let template = attribute(&templates, "initialization").ok_or("dash-initialization-required")?;
    let initialization = InitReference {
        bases,
        path: initialization_path(template, rep)?,
        range: None,
    };
    if let Some(media) = attribute(&templates, "media")
        && aliases_media(source, &initialization, media, rep)?
    {
        return Err("dash-initialization-media-alias");
    }
    Ok(initialization)
}

fn base_url(base: Node<'_, '_>) -> Result<String, &'static str> {
    if base.attributes().len() > 0 || base.children().any(|node| node.is_element()) {
        return Err("dash-base-url-not-supported");
    }
    let mut reference = String::new();
    for text in base
        .children()
        .filter(Node::is_text)
        .filter_map(|node| node.text())
    {
        if reference.len() + text.len() > MAX_REFERENCE_BYTES {
            return Err("dash-base-url-not-supported");
        }
        reference.push_str(text);
    }
    let reference = reference.trim();
    if reference.is_empty() || reference.chars().any(char::is_control) {
        return Err("dash-base-url-not-supported");
    }
    Ok(reference.into())
}

fn initialization_path(template: &str, rep: Node<'_, '_>) -> Result<String, &'static str> {
    let values = template_values(template, rep, false)?;
    let path = expand(template, values.id, &values.bandwidth, 0, 0).map_err(|error| error.0)?;
    if path.trim().is_empty() || path.chars().any(char::is_control) {
        return Err("dash-initialization-reference-not-supported");
    }
    Ok(path)
}

struct TemplateValues<'a> {
    id: &'a str,
    bandwidth: String,
    numeric: bool,
}

fn template_values<'a>(
    template: &str,
    rep: Node<'a, '_>,
    media: bool,
) -> Result<TemplateValues<'a>, &'static str> {
    if template.len() > MAX_REFERENCE_BYTES {
        return Err("dash-template-size-limit");
    }
    let mut id = "";
    let mut bandwidth = String::new();
    let mut numeric = None;
    let mut tokens = template.split('$').skip(1);
    while let Some(token) = tokens.next() {
        if tokens.next().is_none() {
            return Err("dash-invalid-template");
        }
        match token {
            "" => (),
            "RepresentationID" => {
                id = rep.attribute("id").unwrap_or_default();
                if id.len() > 128 {
                    return Err("dash-template-size-limit");
                }
                if id.trim().is_empty() {
                    return Err("dash-initialization-template-value-required");
                }
            }
            "Bandwidth" => {
                bandwidth = rep
                    .attribute("bandwidth")
                    .filter(|value| {
                        value.len() <= 32 && value.bytes().all(|byte| byte.is_ascii_digit())
                    })
                    .and_then(|value| value.parse::<u32>().ok())
                    .ok_or("dash-initialization-template-value-required")?
                    .to_string();
            }
            _ => {
                let name = token.split('%').next().unwrap_or_default();
                if !media
                    || !matches!(name, "Number" | "Time")
                    || numeric.is_some_and(|previous| previous != name)
                {
                    return Err("dash-template-expression-not-supported");
                }
                numeric = Some(name);
            }
        }
    }
    Ok(TemplateValues {
        id,
        bandwidth,
        numeric: numeric.is_some(),
    })
}

fn aliases_media(
    source: &Location,
    init: &InitReference,
    media: &str,
    rep: Node<'_, '_>,
) -> Result<bool, &'static str> {
    // Both probes are wider than the supported decimal padding. Each begins
    // with a digit that occurs nowhere else in that probe.
    const PROBE: u64 = 10_000_000_000_000_000_000;
    const CHECK_PROBE: u64 = 12_222_222_222_222_222_222;
    let key = |reference: &str| Reader::reference_key(source, &init.bases, reference);
    let init_key = key(&init.path).ok_or("invalid-diagnostic-reference")?;
    let values = template_values(media, rep, true).map_err(|_| UNSUPPORTED_MEDIA)?;
    let expand_media = |value| {
        expand(media, values.id, &values.bandwidth, value, value).map_err(|_| UNSUPPORTED_MEDIA)
    };
    let resolved_media = |value| key(&expand_media(value)?).ok_or(UNSUPPORTED_MEDIA);
    if !values.numeric {
        return Ok(resolved_media(0)? == init_key);
    }

    let marker = PROBE.to_string();
    let reference = expand_media(PROBE)?;
    let parts = urlsplit(&reference, "").map_err(|_| UNSUPPORTED_MEDIA)?;
    if parts.scheme.contains(&marker)
        || parts.netloc.contains(&marker)
        || crosses_escape(&reference, &marker)
    {
        return Err(UNSUPPORTED_MEDIA);
    }
    let sample = key(&reference).ok_or(UNSUPPORTED_MEDIA)?;
    if sample.replace(&marker, &CHECK_PROBE.to_string()) != resolved_media(CHECK_PROBE)? {
        return Err(UNSUPPORTED_MEDIA);
    }
    let Some((prefix, _)) = sample.split_once(&marker) else {
        // Resolution can remove a numeric path component with a dot segment.
        return Ok(sample == init_key);
    };
    let Some(after_prefix) = init_key.strip_prefix(prefix) else {
        return Ok(false);
    };
    // Any matching expansion must start its first surviving substitution here.
    // Replay each possible decimal width through the actual expander and resolver
    // so padding and repeated uses of the same value are checked together.
    let digits = after_prefix
        .bytes()
        .take(marker.len())
        .take_while(u8::is_ascii_digit)
        .count();
    for width in 1..=digits {
        if let Ok(value) = after_prefix[..width].parse::<u64>()
            && resolved_media(value).is_ok_and(|candidate| candidate == init_key)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn crosses_escape(reference: &str, marker: &str) -> bool {
    reference.match_indices(marker).any(|(start, _)| {
        let prefix = &reference.as_bytes()[..start];
        prefix.ends_with(b"%") || matches!(prefix, [.., b'%', digit] if digit.is_ascii_hexdigit())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targets(bytes: &[u8]) -> Result<Vec<Target>, &'static str> {
        targets_in(
            bytes,
            &Location::Local {
                path: "manifest.mpd".into(),
                case: super::super::reader::LocalCase::Sensitive,
            },
        )
    }

    const KID: &str = "11112222-3333-4444-AAAA-555566667777";
    const OTHER_KID: &str = "88889999-AAAA-BBBB-CCCC-DDDDEEEEFFFF";

    #[test]
    fn inherits_namespaced_declarations_and_expands_only_initialization() {
        let manifest = format!(
            r#"<d:MPD xmlns:d="urn:mpeg:dash:schema:mpd:2011" xmlns:k="urn:mpeg:cenc:2013">
  <d:BaseURL>assets/</d:BaseURL>
  <d:Period>
    <d:BaseURL>nested/</d:BaseURL>
    <d:SegmentTemplate initialization="init-$RepresentationID$-$$-$Bandwidth$.mp4"/>
    <d:AdaptationSet contentType="video">
      <d:ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011" value="cenc:00000001" k:default_KID="{KID}"/>
      <d:ContentProtection schemeIdUri="URN:UUID:EDEF8BA9-79D6-4ACE-A3C8-27DCD51D21ED" value="vendor-label"/>
      <d:Representation id="v1" bandwidth="300000">
        <d:BaseURL>first/</d:BaseURL>
        <d:ContentProtection schemeIdUri="urn:uuid:9a04f079-9840-4286-ab92-e65be0885f95">
          <d:Laurl>https://example.invalid/license</d:Laurl>
        </d:ContentProtection>
        <d:SegmentTemplate media="$Number$.m4s">
          <d:SegmentTimeline><d:S d="1" r="1000000000"/></d:SegmentTimeline>
        </d:SegmentTemplate>
      </d:Representation>
      <d:Representation id="v2" bandwidth="600000">
        <d:SegmentTemplate initialization="override.mp4"/>
        <d:ContentProtection schemeIdUri="urn:uuid:00000000-0000-0000-0000-000000000001"/>
      </d:Representation>
    </d:AdaptationSet>
  </d:Period>
</d:MPD>"#
        );
        let tracks = targets(manifest.as_bytes()).unwrap();
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].label, "dash-0000");
        assert_eq!(tracks[0].line, 9);
        assert_eq!(tracks[0].kind, TrackKind::Video);
        assert_eq!(tracks[0].scheme, Some(Protection::Cenc));
        assert_eq!(tracks[0].kids, [KID.to_ascii_lowercase()]);
        assert_eq!(
            tracks[0].drms,
            [
                "9a04f079-9840-4286-ab92-e65be0885f95",
                "edef8ba9-79d6-4ace-a3c8-27dcd51d21ed"
            ]
        );
        let init = tracks[0].init.as_ref().unwrap();
        assert_eq!(init.bases, ["assets/", "nested/", "first/"]);
        assert_eq!(init.path, "init-v1-$-300000.mp4");
        assert_eq!(init.range, None);
        assert_eq!(tracks[0].reason, None);
        assert_eq!(tracks[1].label, "dash-0001");
        assert_eq!(tracks[1].line, 18);
        assert_eq!(
            tracks[1].drms,
            [
                "00000000-0000-0000-0000-000000000001",
                "edef8ba9-79d6-4ace-a3c8-27dcd51d21ed"
            ]
        );
        assert_eq!(tracks[1].init.as_ref().unwrap().path, "override.mp4");
    }

    #[test]
    fn absent_and_foreign_declarations_leave_facts_unknown() {
        let manifest = format!(
            r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" xmlns:other="urn:example">
  <Period><AdaptationSet mimeType="audio/mp4">
    <SegmentTemplate initialization="audio.mp4"/>
    <Representation id="example">
      <other:ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011" value="cenc" other:default_KID="{KID}"/>
      <ContentProtection schemeIdUri="https://example.invalid/private" value="widevine" default_KID="{KID}"/>
    </Representation>
    <Representation id="plain"/>
  </AdaptationSet></Period>
</MPD>"#
        );
        let tracks = targets(manifest.as_bytes()).unwrap();
        assert_eq!(tracks.len(), 2);
        for track in tracks {
            assert_eq!(track.kind, TrackKind::Audio);
            assert_eq!(track.scheme, None);
            assert_eq!(track.kids, Vec::<String>::new());
            assert_eq!(track.drms, Vec::<String>::new());
            assert!(track.init.is_some());
        }
    }

    #[test]
    fn conflicting_or_malformed_declarations_cannot_supply_partial_kid_sets() {
        let manifest = format!(
            r#"<MPD xmlns:c="urn:mpeg:cenc:2013">
  <Period><AdaptationSet>
    <ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011" value="cenc" c:default_KID="{KID}"/>
    <SegmentTemplate initialization="init.mp4"/>
    <Representation id="matching">
      <ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011" value="cenc" c:default_KID="{KID} {KID}"/>
    </Representation>
    <Representation id="conflicting">
      <ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011" value="cbcs" c:default_KID="{OTHER_KID}"/>
    </Representation>
    <Representation id="malformed">
      <ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011" value="cenc:zz" c:default_KID="{KID} invalid"/>
      <ContentProtection schemeIdUri="urn:uuid:invalid"/>
    </Representation>
    <Representation id="wrapped">
      <ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011" value="cenc" c:default_KID="&#xA0;1111222233334444AAAA555566667777&#xA0;"/>
      <ContentProtection schemeIdUri="urn:uuid: 0x1111222233334444AAAA555566667777 "/>
    </Representation>
  </AdaptationSet></Period>
</MPD>"#
        );
        let tracks = targets(manifest.as_bytes()).unwrap();
        assert_eq!(tracks.len(), 4);
        assert_eq!(tracks[0].scheme, Some(Protection::Cenc));
        assert_eq!(tracks[0].kids, [KID.to_ascii_lowercase()]);
        for track in &tracks[1..3] {
            assert_eq!(track.scheme, None);
            assert_eq!(track.kids, Vec::<String>::new());
            assert_eq!(track.drms, Vec::<String>::new());
            assert!(track.init.is_some());
        }
        assert_eq!(tracks[3].line, 15);
        assert_eq!(tracks[3].scheme, Some(Protection::Cenc));
        assert_eq!(tracks[3].kids, Vec::<String>::new());
        assert_eq!(tracks[3].drms, Vec::<String>::new());
    }

    #[test]
    fn unsupported_addressing_can_leave_sibling_targets_resolvable() {
        let tracks = targets(
            br#"<MPD><Period><AdaptationSet mimeType="video/mp4">
  <SegmentTemplate initialization="base.mp4"/>
  <Representation id="v1"><SegmentList><Initialization sourceURL="list.mp4"/></SegmentList></Representation>
  <Representation id="v2"><BaseURL>a/</BaseURL><BaseURL>b/</BaseURL></Representation>
  <Representation id="v3"><SegmentTemplate initialization="time-$Time$.mp4"/></Representation>
  <Representation><SegmentTemplate initialization="id-$RepresentationID$.mp4"/></Representation>
  <Representation id="v5"/>
</AdaptationSet></Period></MPD>"#,
        )
        .unwrap();
        assert_eq!(tracks.len(), 5);
        assert_eq!(tracks[0].line, 3);
        assert_eq!(
            tracks[0].reason,
            Some("dash-initialization-addressing-not-supported")
        );
        assert_eq!(tracks[1].reason, Some("dash-ambiguous-element"));
        assert_eq!(
            tracks[2].reason,
            Some("dash-template-expression-not-supported")
        );
        assert_eq!(
            tracks[3].reason,
            Some("dash-initialization-template-value-required")
        );
        assert!(tracks[..4].iter().all(|track| track.init.is_none()));
        assert_eq!(tracks[4].init.as_ref().unwrap().path, "base.mp4");
    }

    #[test]
    fn xml_base_leaves_a_source_positioned_unavailable_target() {
        let manifest = concat!(
            "<MPD>\r",
            "<Period><AdaptationSet contentType='video'>\r\n",
            "<SegmentTemplate initialization='base.mp4'/>\n",
            "<Representation id='local'/>\r",
            "<Representation xml:base='assets/'/>",
            "</AdaptationSet></Period></MPD>",
        );
        let tracks = targets(manifest.as_bytes()).unwrap();
        assert_eq!(tracks.len(), 2);
        assert_eq!(
            tracks.iter().map(|track| track.line).collect::<Vec<_>>(),
            [4, 5]
        );
        assert_eq!(tracks[0].init.as_ref().unwrap().path, "base.mp4");
        assert_eq!(tracks[1].reason, Some("dash-base-url-not-supported"));
        assert_eq!(tracks[1].init, None);
    }

    #[test]
    fn refuses_external_presentation_scopes_with_or_without_inline_representations() {
        for body in [
            "<AdaptationSet x:href='external.xml'/>",
            "<AdaptationSet><Representation x:href='external.xml'/></AdaptationSet>",
        ] {
            let manifest = format!(
                "<MPD xmlns:x='http://www.w3.org/1999/xlink'><Period>
                   <AdaptationSet><Representation>
                     <SegmentTemplate initialization='init.mp4' media='seg-$Number$.m4s'/>
                   </Representation></AdaptationSet>
                   {body}
                 </Period></MPD>"
            );
            assert_eq!(
                targets(manifest.as_bytes()),
                Err("dash-external-scope-not-supported")
            );
        }
    }

    #[test]
    fn refuses_inherited_media_that_can_alias_initialization() {
        for (init, media) in [
            ("init.mp4", "init.mp4"),
            ("init.mp4", "track/../init%2Emp4"),
            ("init.mp4", "$Number$/../init.mp4"),
            ("seg-57.mp4", "seg-$Number$.mp4"),
            ("seg-00057.mp4", "seg-$Time%05d$.mp4"),
            ("57/seg-00057.mp4", "$Time$/seg-$Time%05d$.mp4"),
        ] {
            let manifest = format!(
                "<MPD><BaseURL>assets/</BaseURL><Period>
                   <AdaptationSet><SegmentTemplate media='{media}'/>
                     <Representation><SegmentTemplate initialization='{init}'/></Representation>
                   </AdaptationSet>
                 </Period></MPD>"
            );
            let target = &targets(manifest.as_bytes()).unwrap()[0];
            assert_eq!(target.init, None, "initialization {init}, media {media}");
            assert_eq!(target.reason, Some("dash-initialization-media-alias"));
        }
    }

    #[test]
    fn resolves_distinct_init_and_numeric_media_templates_without_reading_media() {
        for (init, media) in [
            (
                "$RepresentationID$/init.mp4",
                "$RepresentationID$/seg-$Number$.m4s",
            ),
            ("seg-00057.mp4", "seg-$Number$.mp4"),
        ] {
            let manifest = format!(
                "<MPD><Period><AdaptationSet><Representation id='video'>
                   <SegmentTemplate initialization='{init}' media='{media}'/>
                 </Representation></AdaptationSet></Period></MPD>"
            );
            let target = &targets(manifest.as_bytes()).unwrap()[0];
            assert!(target.init.is_some(), "{:?}", target.reason);
            assert_eq!(target.reason, None);
        }
    }

    #[test]
    fn checks_remote_media_against_the_effective_manifest_location() {
        let source = Location::Remote("https://example.invalid/manifests/video.mpd".into());
        let manifest =
            br#"<MPD><BaseURL>../assets/</BaseURL><Period><AdaptationSet><Representation>
          <SegmentTemplate initialization="segment-007.mp4?variant=video"
            media="https://EXAMPLE.invalid:443/assets/segment-$Number%03d$.mp4?variant=video"/>
        </Representation></AdaptationSet></Period></MPD>"#;
        let target = &targets_in(manifest, &source).unwrap()[0];
        assert_eq!(target.init, None);
        assert_eq!(target.reason, Some("dash-initialization-media-alias"));
    }

    #[test]
    fn refuses_media_whose_numeric_reference_is_unsupported() {
        let source = Location::Remote("https://example.invalid/manifest.mpd".into());
        for media in [
            "https://$Number$.example.invalid/segment.mp4",
            "segment-%3$Number$.mp4",
            "segment-$Number$-$Time$.mp4",
        ] {
            let manifest = format!(
                "<MPD><Period><AdaptationSet><Representation>
                   <SegmentTemplate initialization='init.mp4' media='{media}'/>
                 </Representation></AdaptationSet></Period></MPD>"
            );
            let target = &targets_in(manifest.as_bytes(), &source).unwrap()[0];
            assert_eq!(target.init, None);
            assert_eq!(target.reason, Some(UNSUPPORTED_MEDIA));
        }
    }

    #[test]
    fn rejects_unsupported_presentations_before_discovering_references() {
        for (manifest, reason) in [
            (
                "<MPD type='dynamic'><Period/></MPD>",
                "dash-static-presentation-required",
            ),
            (
                "<MPD><Period/><Period/></MPD>",
                "dash-single-period-required",
            ),
            (
                "<MPD><Period/><Representation/></MPD>",
                "dash-representation-structure-not-supported",
            ),
            (
                "<MPD xmlns='urn:example'><Period/></MPD>",
                "dash-static-presentation-required",
            ),
            ("<MPD><Period>", "dash-invalid-xml"),
            ("<!DOCTYPE MPD><MPD><Period/></MPD>", "dash-invalid-xml"),
            ("<MPD><Period/></MPD>", "dash-no-representations"),
        ] {
            assert_eq!(targets(manifest.as_bytes()), Err(reason));
        }
        let manifest = format!(
            "<MPD><Period><AdaptationSet>{}</AdaptationSet></Period></MPD>",
            "<Representation/>".repeat(crate::conversion::dash::MAX_TRACKS + 1)
        );
        assert_eq!(targets(manifest.as_bytes()), Err("dash-track-limit"));
    }
}
