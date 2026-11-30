//! Playlist declarations and initialization references for finite HLS presentations.

use super::{InitReference, Target, normalize_kid, reader::ReferenceIdentity};
use crate::{
    inspection::{MAX_MANIFEST_BYTES, Protection, TrackKind},
    m3u8::{Attributes, parse_attributes},
    source::playlist::byte_range,
};
use std::collections::{BTreeMap, BTreeSet};

const MAX_LINES: usize = 65_536;
const MAX_REFERENCES: usize = 128;
const MAX_KEY_FORMATS: usize = 64;
const INVALID_PLAYLIST: &str = "hls-invalid-playlist";
const INVALID_REFERENCE: &str = "hls-reference-unresolved";
const VARIABLE_SUBSTITUTION: &str = "hls-variable-substitution-unsupported";
const MULTIPLEXED_VARIANT: &str = "hls-multiplexed-variant-unsupported";
const MISSING_MAP: &str = "hls-init-map-missing";
const WHOLE_RESOURCE_ENCRYPTION: &str = "hls-whole-resource-encryption-unsupported";
const NULL_ID: &str = "00000000-0000-0000-0000-000000000000";

type Range = (u64, u64);
type ReferenceId = [u8; 32];
type Identify<'a> = dyn Fn(&str) -> Option<ReferenceIdentity> + 'a;

pub(super) enum Playlist {
    Master(Vec<PlaylistRef>, RoleReferences),
    Media(Vec<Target>, RoleReferences),
}

#[derive(Default)]
pub(super) struct RoleReferences {
    keys: BTreeSet<ReferenceId>,
    segments: BTreeMap<ReferenceId, Vec<Option<Range>>>,
}

impl RoleReferences {
    pub(super) fn count(&self) -> usize {
        self.keys.len() + self.segments.values().map(Vec::len).sum::<usize>()
    }

    pub(super) fn initialization_conflict(
        &self,
        alias: &ReferenceId,
        range: Option<Range>,
    ) -> Option<&'static str> {
        if self.keys.contains(alias) {
            return Some("hls-init-reuses-key-uri");
        }
        let ranges = self.segments.get(alias)?;
        let Some((start, end)) = range else {
            return Some("hls-init-reuses-media-uri");
        };
        ranges
            .iter()
            .any(|range| {
                range
                    .is_none_or(|(media_start, media_end)| media_start <= end && start <= media_end)
            })
            .then_some("hls-init-overlaps-media-range")
    }
}

pub(super) struct PlaylistRef {
    pub(super) path: String,
    pub(super) line: usize,
    pub(super) kind: TrackKind,
    identity: Option<ReferenceId>,
}

fn tag_value(line: &str) -> (&str, &str) {
    line.split_once(':').unwrap_or((line, ""))
}

fn master_tag(tag: &str) -> bool {
    matches!(
        tag,
        "#EXT-X-STREAM-INF"
            | "#EXT-X-I-FRAME-STREAM-INF"
            | "#EXT-X-MEDIA"
            | "#EXT-X-SESSION-KEY"
            | "#EXT-X-SESSION-DATA"
            | "#EXT-X-CONTENT-STEERING"
    )
}

fn media_tag(tag: &str) -> bool {
    matches!(
        tag,
        "#EXTINF"
            | "#EXT-X-TARGETDURATION"
            | "#EXT-X-MEDIA-SEQUENCE"
            | "#EXT-X-DISCONTINUITY-SEQUENCE"
            | "#EXT-X-MAP"
            | "#EXT-X-KEY"
            | "#EXT-X-BYTERANGE"
            | "#EXT-X-ENDLIST"
            | "#EXT-X-PLAYLIST-TYPE"
            | "#EXT-X-I-FRAMES-ONLY"
            | "#EXT-X-PART"
            | "#EXT-X-PRELOAD-HINT"
            | "#EXT-X-SKIP"
    )
}

fn attributes(value: &str) -> Result<Attributes, &'static str> {
    // Bound the work in the shared parser's duplicate-name check.
    if value.is_empty() || value.bytes().filter(|&byte| byte == b',').take(128).count() == 128 {
        return Err("hls-invalid-attributes");
    }
    parse_attributes(value).map_err(|_| "hls-invalid-attributes")
}

fn usable_reference(value: &str) -> bool {
    !value.is_empty() && !value.chars().any(char::is_control)
}

fn uses_variable_references(line: &str) -> bool {
    let tag = tag_value(line).0;
    (!line.starts_with('#')
        || master_tag(tag)
        || matches!(
            tag,
            "#EXT-X-KEY"
                | "#EXT-X-MAP"
                | "#EXT-X-PART"
                | "#EXT-X-PRELOAD-HINT"
                | "#EXT-X-RENDITION-REPORT"
        ))
        && line.contains("{$")
}

struct Variant {
    kind: VariantKind,
    audio: Option<String>,
    video: Option<String>,
}

enum VariantKind {
    Single(TrackKind),
    Mixed,
}

fn stream_variant(attrs: &Attributes) -> Variant {
    let has_resolution = attrs
        .get("RESOLUTION")
        .and_then(|value| value.split_once('x'))
        .is_some_and(|(width, height)| {
            [width, height].into_iter().all(|dimension| {
                dimension.bytes().all(|byte| byte.is_ascii_digit())
                    && dimension.parse::<u32>().is_ok_and(|size| size > 0)
            })
        });
    let codecs = attrs.get("CODECS");
    let kinds = codecs
        .into_iter()
        .flat_map(|value| value.split(','))
        .map(|codec| {
            let prefix = codec.trim().split('.').next().unwrap_or("");
            match prefix.to_ascii_lowercase().as_str() {
                "mp4a" | "ac-3" | "ec-3" | "ac-4" | "opus" | "flac" | "alac" => TrackKind::Audio,
                "avc1" | "avc3" | "hvc1" | "hev1" | "av01" | "vp09" | "dvh1" | "dvhe" => {
                    TrackKind::Video
                }
                _ => TrackKind::Unknown,
            }
        });
    let audio = attrs.get("AUDIO");
    let video = attrs.get("VIDEO");
    let has_audio = audio.is_some() || kinds.clone().any(|kind| kind == TrackKind::Audio);
    let has_video =
        has_resolution || video.is_some() || kinds.clone().any(|kind| kind == TrackKind::Video);
    let kind = if has_audio && has_video {
        VariantKind::Mixed
    } else {
        VariantKind::Single(match common(kinds) {
            Some(TrackKind::Audio) if !has_resolution => TrackKind::Audio,
            Some(TrackKind::Video) => TrackKind::Video,
            None if codecs.is_none() && has_resolution => TrackKind::Video,
            _ => TrackKind::Unknown,
        })
    };
    Variant {
        kind,
        audio: audio.map(str::to_owned),
        video: video.map(str::to_owned),
    }
}

fn push_reference(
    refs: &mut Vec<PlaylistRef>,
    path: &str,
    line: usize,
    kind: TrackKind,
    identify: &Identify<'_>,
) -> Result<usize, &'static str> {
    if !usable_reference(path) {
        return Err(INVALID_REFERENCE);
    }
    if refs.len() == MAX_REFERENCES {
        return Err("hls-reference-limit");
    }
    let index = refs.len();
    refs.push(PlaylistRef {
        path: path.into(),
        line,
        kind,
        identity: identify(path).map(|item| item.alias),
    });
    Ok(index)
}

enum Rendition {
    Inline,
    Playlist(Option<ReferenceId>),
}

type RenditionGroup = BTreeMap<String, Vec<Rendition>>;

#[derive(Default)]
struct Renditions {
    audio: RenditionGroup,
    video: RenditionGroup,
}

impl Renditions {
    fn add(
        &mut self,
        attrs: &Attributes,
        refs: &mut Vec<PlaylistRef>,
        line: usize,
        identify: &Identify<'_>,
    ) -> Result<(), &'static str> {
        let kind = match attrs.get("TYPE") {
            Some("AUDIO") => TrackKind::Audio,
            Some("VIDEO") => TrackKind::Video,
            Some("SUBTITLES") => TrackKind::Text,
            Some("CLOSED-CAPTIONS") => return Ok(()),
            _ => return Err(INVALID_PLAYLIST),
        };
        let member = match attrs.get("URI") {
            Some(path) => {
                let index = push_reference(refs, path, line, kind, identify)?;
                Rendition::Playlist(refs[index].identity)
            }
            None if kind == TrackKind::Text => return Err(INVALID_REFERENCE),
            None => Rendition::Inline,
        };
        let groups = match kind {
            TrackKind::Audio => &mut self.audio,
            TrackKind::Video => &mut self.video,
            _ => return Ok(()),
        };
        if let Some(name) = attrs.get("GROUP-ID") {
            groups.entry(name.into()).or_default().push(member);
        }
        Ok(())
    }

    fn primary_kind(
        &self,
        variant: &Variant,
        identity: Option<ReferenceId>,
    ) -> Result<TrackKind, &'static str> {
        let audio = variant
            .audio
            .as_ref()
            .and_then(|name| self.audio.get(name))
            .map(Vec::as_slice);
        let video = variant
            .video
            .as_ref()
            .and_then(|name| self.video.get(name))
            .map(Vec::as_slice);
        // A URI-less rendition is carried inside the primary media playlist.
        let carried = |group: Option<&[Rendition]>| {
            group.is_some_and(|members| {
                members.iter().any(|member| match member {
                    Rendition::Inline => true,
                    Rendition::Playlist(Some(member)) => Some(*member) == identity,
                    Rendition::Playlist(None) => false,
                })
            })
        };
        match variant.kind {
            VariantKind::Single(TrackKind::Unknown) => match (carried(audio), carried(video)) {
                (true, false) => Ok(TrackKind::Audio),
                (false, true) => Ok(TrackKind::Video),
                (false, false) => Ok(TrackKind::Unknown),
                (true, true) => Err(MULTIPLEXED_VARIANT),
            },
            VariantKind::Single(kind) => Ok(kind),
            VariantKind::Mixed => {
                let identity = identity.ok_or(MULTIPLEXED_VARIANT)?;
                let external = |group: Option<&[Rendition]>| {
                    group.is_some_and(|members| {
                        members.iter().all(|member| {
                            matches!(member, Rendition::Playlist(Some(member)) if *member != identity)
                        })
                    })
                };
                match (external(audio), external(video)) {
                    (true, false) => Ok(TrackKind::Video),
                    (false, true) => Ok(TrackKind::Audio),
                    _ => Err(MULTIPLEXED_VARIANT),
                }
            }
        }
    }
}

fn master<'a>(
    lines: impl Iterator<Item = (usize, &'a str)>,
    identify: &Identify<'_>,
) -> Result<Playlist, &'static str> {
    let mut refs = Vec::new();
    let mut variant = None;
    let mut renditions = Renditions::default();
    let mut variants = Vec::new();
    let mut key_resources = BTreeSet::new();
    for (line_number, line) in lines {
        let (tag, value) = tag_value(line);
        if media_tag(tag) {
            return Err("hls-ambiguous-playlist");
        }
        match tag {
            "#EXT-X-STREAM-INF" => {
                if variant.is_some() {
                    return Err(INVALID_REFERENCE);
                }
                let attrs = attributes(value)?;
                if !attrs
                    .get("BANDWIDTH")
                    .is_some_and(|value| value.parse::<u64>().is_ok_and(|number| number > 0))
                {
                    return Err(INVALID_PLAYLIST);
                }
                variant = Some(stream_variant(&attrs));
            }
            "#EXT-X-I-FRAME-STREAM-INF" => {
                let attrs = attributes(value)?;
                if matches!(stream_variant(&attrs).kind, VariantKind::Mixed) {
                    return Err(MULTIPLEXED_VARIANT);
                }
                let path = attrs.get("URI").ok_or(INVALID_REFERENCE)?;
                push_reference(&mut refs, path, line_number, TrackKind::Video, identify)?;
            }
            "#EXT-X-MEDIA" => {
                renditions.add(&attributes(value)?, &mut refs, line_number, identify)?;
            }
            "#EXT-X-SESSION-KEY" => {
                if let Some(identity) = attributes(value)?.get("URI").and_then(identify) {
                    key_resources.insert(identity.alias);
                }
            }
            _ if !line.starts_with('#') => {
                let variant = variant.take().ok_or("hls-ambiguous-playlist")?;
                let index =
                    push_reference(&mut refs, line, line_number, TrackKind::Unknown, identify)?;
                variants.push((index, variant));
            }
            _ => {}
        }
    }
    if variant.is_some() || refs.is_empty() {
        return Err(INVALID_REFERENCE);
    }
    if refs
        .iter()
        .filter_map(|item| item.identity)
        .any(|id| key_resources.contains(&id))
    {
        return Err("hls-playlist-reuses-key-uri");
    }
    for (index, variant) in variants {
        let reference = &mut refs[index];
        reference.kind = renditions.primary_kind(&variant, reference.identity)?;
    }
    Ok(Playlist::Master(
        refs,
        RoleReferences {
            keys: key_resources,
            segments: BTreeMap::new(),
        },
    ))
}

fn system_id(format: &str) -> Option<String> {
    match format.to_ascii_lowercase().as_str() {
        "com.apple.streamingkeydelivery" => Some("94ce86fb-07ff-4f43-adb8-93d2fa968ca2".into()),
        "com.microsoft.playready" => Some("9a04f079-9840-4286-ab92-e65be0885f95".into()),
        format => format
            .strip_prefix("urn:uuid:")
            .and_then(normalize_kid)
            .filter(|id| id != NULL_ID),
    }
}

struct Key {
    scheme: Option<Protection>,
    kid: KeyId,
    system: Option<String>,
}

#[derive(Clone, Default)]
enum KeyId {
    #[default]
    Absent,
    Declared {
        value: String,
        complete: bool,
    },
    Invalid,
    Conflict,
}

impl KeyId {
    fn from_attribute(value: Option<&str>) -> Self {
        let Some(value) = value else {
            return Self::Absent;
        };
        match normalize_kid(value).filter(|value| value != NULL_ID) {
            Some(value) => Self::Declared {
                value,
                complete: true,
            },
            None => Self::Invalid,
        }
    }

    fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Invalid, _) | (_, Self::Invalid) => Self::Invalid,
            (Self::Conflict, _) | (_, Self::Conflict) => Self::Conflict,
            (Self::Absent, Self::Absent) => Self::Absent,
            (Self::Declared { value, .. }, Self::Absent)
            | (Self::Absent, Self::Declared { value, .. }) => Self::Declared {
                value,
                complete: false,
            },
            (
                Self::Declared { value, complete },
                Self::Declared {
                    value: other,
                    complete: other_complete,
                },
            ) => {
                if value == other {
                    Self::Declared {
                        value,
                        complete: complete && other_complete,
                    }
                } else {
                    Self::Conflict
                }
            }
        }
    }

    fn report(self, scheme: Option<Protection>) -> (Option<String>, Option<&'static str>) {
        match self {
            Self::Absent => (None, None),
            Self::Declared {
                value,
                complete: true,
            } if scheme.is_some() => (Some(value), None),
            Self::Declared { .. } => (None, Some("hls-default-kid-unresolved")),
            Self::Invalid => (None, Some("hls-key-id-invalid")),
            Self::Conflict => (None, Some("hls-key-id-conflict")),
        }
    }
}

fn common<T: PartialEq>(mut values: impl Iterator<Item = T>) -> Option<T> {
    let first = values.next()?;
    values.all(|value| first == value).then_some(first)
}

struct Declaration {
    scheme: Option<Protection>,
    kid: KeyId,
    drms: BTreeSet<String>,
    whole_resource: bool,
}

impl Declaration {
    fn from_keys(keys: &BTreeMap<String, Key>) -> Self {
        // Key formats can supply the same key through distinct declarations.
        let mut explicit_kids = keys
            .values()
            .map(|key| &key.kid)
            .filter(|kid| !matches!(kid, KeyId::Absent));
        let first_kid = explicit_kids.next().cloned().unwrap_or_default();
        Self {
            scheme: if keys.is_empty() {
                Some(Protection::Clear)
            } else {
                common(keys.values().map(|key| key.scheme)).flatten()
            },
            kid: explicit_kids.cloned().fold(first_kid, KeyId::merge),
            drms: keys.values().filter_map(|key| key.system.clone()).collect(),
            whole_resource: keys
                .values()
                .any(|key| key.scheme == Some(Protection::HlsAes128)),
        }
    }

    fn merge(&mut self, other: Self) {
        if self.scheme != other.scheme {
            self.scheme = None;
        }
        self.kid = std::mem::take(&mut self.kid).merge(other.kid);
        self.drms.extend(other.drms);
        self.whole_resource |= other.whole_resource;
    }
}

fn merge_declaration(previous: &mut Option<Declaration>, current: Declaration) {
    match previous {
        Some(previous) => previous.merge(current),
        None => *previous = Some(current),
    }
}

struct Association {
    line: usize,
    init: Option<Initialization>,
    reason: Option<&'static str>,
    at_map: Option<Declaration>,
    at_segments: Option<Declaration>,
    previous_key_line: Option<usize>,
}

impl Association {
    fn new(line: usize, init: Result<Initialization, &'static str>) -> Self {
        let (init, reason) = match init {
            Ok(init) => (Some(init), None),
            Err(reason) => (None, Some(reason)),
        };
        Self {
            line,
            init,
            reason,
            at_map: None,
            at_segments: None,
            previous_key_line: None,
        }
    }

    fn target(self, resources: &RoleReferences) -> Option<Target> {
        let mut declaration = self.at_segments?;
        if let Some(at_map) = self.at_map {
            if at_map.scheme != Some(Protection::Clear) && at_map.scheme != declaration.scheme {
                declaration.scheme = None;
            }
            // The segment key can change without a new initialization section.
            declaration.kid = at_map.kid.merge(declaration.kid);
            declaration.whole_resource |= at_map.whole_resource;
        } else if matches!(
            declaration.scheme,
            Some(Protection::Cbcs | Protection::Cenc)
        ) {
            declaration.scheme = None;
        }

        let init_rejection = self.reason.or_else(|| {
            let init = self.init.as_ref()?;
            if declaration.whole_resource {
                return Some(WHOLE_RESOURCE_ENCRYPTION);
            }
            resources.initialization_conflict(&init.identity.alias, init.reference.range)
        });
        let (kid, kid_reason) = declaration.kid.report(declaration.scheme);
        Some(Target {
            label: String::new(),
            line: self.line,
            kind: TrackKind::Unknown,
            scheme: declaration.scheme,
            kids: kid.into_iter().collect(),
            drms: declaration.drms.into_iter().collect(),
            init: self
                .init
                .filter(|_| init_rejection.is_none())
                .map(|init| init.reference),
            reason: init_rejection.or(kid_reason),
        })
    }
}

fn bounded_range(value: &str, previous_end: Option<u128>) -> Option<Range> {
    // The caller supplies an end only after matching the resource identity.
    let previous = previous_end.map(|end| ("", end));
    let bytes = byte_range(value, previous, "").ok()?;
    Some((bytes.offset, bytes.offset.checked_add(bytes.length - 1)?))
}

struct Initialization {
    identity: ReferenceIdentity,
    reference: InitReference,
}

fn initialization(value: &str, identify: &Identify<'_>) -> Result<Initialization, &'static str> {
    let attrs = attributes(value)?;
    let path = attrs
        .get("URI")
        .filter(|path| usable_reference(path))
        .ok_or(INVALID_REFERENCE)?;
    let resource_id = identify(path).ok_or(INVALID_REFERENCE)?;
    let range = attrs
        .get("BYTERANGE")
        .map(|value| bounded_range(value, None).ok_or("hls-init-range-unresolved"))
        .transpose()?;
    Ok(Initialization {
        identity: resource_id,
        reference: InitReference {
            bases: Vec::new(),
            path: path.into(),
            range,
        },
    })
}

#[derive(Default)]
struct Media<'a> {
    groups: Vec<Association>,
    current: Option<usize>,
    pending_map: Option<(usize, Declaration)>,
    keys: BTreeMap<String, Key>,
    resources: RoleReferences,
    systems: BTreeSet<String>,
    key_line: usize,
    previous_media_range: Option<(ReferenceId, u128)>,
    pending_range: Option<&'a str>,
    pending_duration: bool,
    ended: bool,
}

impl<'a> Media<'a> {
    fn key(
        &mut self,
        value: &str,
        line: usize,
        identify: &Identify<'_>,
    ) -> Result<(), &'static str> {
        let attrs = attributes(value)?;
        let method = attrs.get("METHOD").ok_or(INVALID_PLAYLIST)?;
        self.key_line = line;
        if method == "NONE" {
            if attrs.len() != 1 {
                return Err(INVALID_PLAYLIST);
            }
            self.keys.clear();
            return Ok(());
        }
        let uri = attrs
            .get("URI")
            .filter(|uri| !uri.chars().any(char::is_control))
            .ok_or(INVALID_PLAYLIST)?;
        let format = attrs.get("KEYFORMAT").unwrap_or("identity");
        if format.len() > 256 || format.chars().any(char::is_control) {
            return Err(INVALID_PLAYLIST);
        }
        if self.keys.len() == MAX_KEY_FORMATS && !self.keys.contains_key(format) {
            return Err("hls-key-format-limit");
        }
        let scheme = match method {
            "AES-128" => Some(Protection::HlsAes128),
            "SAMPLE-AES" => Some(Protection::Cbcs),
            "SAMPLE-AES-CTR" if attrs.get("IV").is_none() => Some(Protection::Cenc),
            _ => None,
        };
        let system = system_id(format);
        if let Some(system) = &system {
            self.systems.insert(system.clone());
            if self.systems.len() > MAX_KEY_FORMATS {
                return Err("hls-key-format-limit");
            }
        }
        let key = Key {
            scheme,
            kid: KeyId::from_attribute(attrs.get("KEYID")),
            system,
        };
        if let Some(identity) = identify(uri) {
            self.resources.keys.insert(identity.alias);
        }
        self.keys.insert(format.into(), key);
        Ok(())
    }

    fn group(&mut self, group: Association) -> Result<usize, &'static str> {
        if self.groups.len() == MAX_REFERENCES {
            return Err("hls-reference-limit");
        }
        let index = self.groups.len();
        self.groups.push(group);
        self.current = Some(index);
        Ok(index)
    }

    fn map(
        &mut self,
        value: &str,
        line: usize,
        identify: &Identify<'_>,
    ) -> Result<(), &'static str> {
        let init = initialization(value, identify);
        let existing = init.as_ref().ok().and_then(|init| {
            self.groups.iter().position(|group| {
                group.init.as_ref().is_some_and(|known| {
                    known.identity.resolved == init.identity.resolved
                        && known.reference.range == init.reference.range
                })
            })
        });
        match existing {
            Some(index) => {
                self.current = Some(index);
            }
            None => {
                self.group(Association::new(line, init))?;
            }
        }
        self.pending_map = Some((line, Declaration::from_keys(&self.keys)));
        Ok(())
    }

    fn segment(
        &mut self,
        path: &str,
        line: usize,
        identify: &Identify<'_>,
    ) -> Result<(), &'static str> {
        if !std::mem::take(&mut self.pending_duration) || !usable_reference(path) {
            return Err(INVALID_PLAYLIST);
        }
        let resource_id = identify(path);
        let resolved = resource_id.map(|item| item.resolved);
        let previous_end = self
            .previous_media_range
            .and_then(|(previous, end)| (Some(previous) == resolved).then_some(end));
        let range = self
            .pending_range
            .take()
            .and_then(|value| bounded_range(value, previous_end));
        self.previous_media_range = resolved.zip(range.map(|(_, end)| u128::from(end) + 1));
        if let Some(id) = resource_id {
            self.resources
                .segments
                .entry(id.alias)
                .or_default()
                .push(range);
        }

        let index = match self.current {
            Some(index) => index,
            None => self.group(Association::new(line, Err(MISSING_MAP)))?,
        };
        let group = &mut self.groups[index];
        if let Some((line, declaration)) = self.pending_map.take() {
            if group.at_map.is_none() {
                group.line = line;
            }
            merge_declaration(&mut group.at_map, declaration);
        }
        if group.previous_key_line != Some(self.key_line) {
            merge_declaration(&mut group.at_segments, Declaration::from_keys(&self.keys));
            group.previous_key_line = Some(self.key_line);
        }
        Ok(())
    }

    fn line(
        &mut self,
        line: &'a str,
        number: usize,
        identify: &Identify<'_>,
    ) -> Result<(), &'static str> {
        if self.ended && (!line.starts_with('#') || line.starts_with("#EXT")) {
            return Err(INVALID_PLAYLIST);
        }
        let (tag, value) = tag_value(line);
        match tag {
            "#EXT-X-KEY" => self.key(value, number, identify)?,
            "#EXT-X-MAP" => self.map(value, number, identify)?,
            "#EXT-X-ENDLIST" if value.is_empty() => self.ended = true,
            "#EXT-X-ENDLIST" => return Err(INVALID_PLAYLIST),
            "#EXTINF" => {
                if self.pending_duration
                    || !value.split_once(',').is_some_and(|(duration, _)| {
                        duration
                            .parse::<f64>()
                            .is_ok_and(|n| n.is_finite() && n >= 0.0)
                    })
                {
                    return Err(INVALID_PLAYLIST);
                }
                self.pending_duration = true;
            }
            "#EXT-X-BYTERANGE" if self.pending_range.is_some() => return Err(INVALID_PLAYLIST),
            "#EXT-X-BYTERANGE" => self.pending_range = Some(value),
            "#EXT-X-PART" | "#EXT-X-PRELOAD-HINT" | "#EXT-X-SKIP" => {
                return Err("hls-partial-playlist-unsupported");
            }
            _ if !line.starts_with('#') => self.segment(line, number, identify)?,
            _ => {}
        }
        Ok(())
    }

    fn finish(self) -> Result<Playlist, &'static str> {
        if !self.ended {
            return Err("hls-live-playlist-unsupported");
        }
        if self.pending_duration || self.pending_range.is_some() {
            return Err(INVALID_PLAYLIST);
        }
        let targets: Vec<_> = self
            .groups
            .into_iter()
            .filter_map(|group| group.target(&self.resources))
            .enumerate()
            .map(|(i, mut target)| {
                target.label = format!("hls-init-{}", i + 1);
                target
            })
            .collect();
        if targets.is_empty() {
            return Err(INVALID_PLAYLIST);
        }
        Ok(Playlist::Media(targets, self.resources))
    }
}

/// Resolve fetchable references for exact reuse and conservative cross-role checks.
pub(super) fn parse_with_reference_ids(
    bytes: &[u8],
    identify: impl Fn(&str) -> Option<ReferenceIdentity>,
) -> Result<Playlist, &'static str> {
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err("manifest-size-limit");
    }
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let text = std::str::from_utf8(bytes).map_err(|_| "manifest-invalid-utf8")?;
    if text.lines().take(MAX_LINES + 1).count() > MAX_LINES {
        return Err("manifest-line-limit");
    }
    if text.contains('\0') {
        return Err(INVALID_PLAYLIST);
    }
    let mut lines = text.lines();
    if lines.next() != Some("#EXTM3U") {
        return Err("hls-invalid-header");
    }
    let lines = lines
        .enumerate()
        .map(|(index, line)| (index + 2, line.trim()))
        .filter(|(_, line)| !line.is_empty());
    if lines
        .clone()
        .any(|(_, line)| uses_variable_references(line))
    {
        return Err(VARIABLE_SUBSTITUTION);
    }
    if lines.clone().any(|(_, line)| master_tag(tag_value(line).0)) {
        return master(lines, &identify);
    }
    let mut media = Media::default();
    for (number, line) in lines {
        media.line(line, number, &identify)?;
    }
    media.finish()
}

#[cfg(test)]
mod tests;

#[cfg(all(test, feature = "lean-conformance"))]
mod lean_bounds;
