//! Playlist declarations and initialization references for finite HLS presentations.

use super::{InitReference, Target, normalize_kid};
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
const MISSING_MAP: &str = "hls-init-map-missing";
const WHOLE_RESOURCE_ENCRYPTION: &str = "hls-whole-resource-encryption-unsupported";
const NULL_ID: &str = "00000000-0000-0000-0000-000000000000";

type Range = (u64, u64);

pub(super) enum Playlist {
    Master(Vec<PlaylistRef>),
    Media(Vec<Target>),
}

pub(super) struct PlaylistRef {
    pub(super) path: String,
    pub(super) line: usize,
    pub(super) kind: TrackKind,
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
    !value.is_empty() && !value.contains("{$") && !value.chars().any(char::is_control)
}

fn variant_kind(attrs: &Attributes) -> TrackKind {
    let audio_only = attrs.get("RESOLUTION").is_none()
        && attrs.get("CODECS").is_some_and(|codecs| {
            codecs.split(',').all(|codec| {
                let prefix = codec.trim().split('.').next().unwrap_or("");
                matches!(
                    prefix.to_ascii_lowercase().as_str(),
                    "mp4a" | "ac-3" | "ec-3" | "ac-4" | "opus" | "flac" | "alac"
                )
            })
        });
    if audio_only {
        TrackKind::Audio
    } else {
        TrackKind::Video
    }
}

fn push_reference(
    refs: &mut Vec<PlaylistRef>,
    path: &str,
    line: usize,
    kind: TrackKind,
) -> Result<(), &'static str> {
    if !usable_reference(path) {
        return Err(INVALID_REFERENCE);
    }
    if refs.len() == MAX_REFERENCES {
        return Err("hls-reference-limit");
    }
    refs.push(PlaylistRef {
        path: path.into(),
        line,
        kind,
    });
    Ok(())
}

fn master<'a>(lines: impl Iterator<Item = (usize, &'a str)>) -> Result<Playlist, &'static str> {
    let mut refs = Vec::new();
    let mut variant = None;
    let mut key_uris = BTreeSet::new();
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
                variant = Some(variant_kind(&attrs));
            }
            "#EXT-X-I-FRAME-STREAM-INF" => {
                let attrs = attributes(value)?;
                let path = attrs.get("URI").ok_or(INVALID_REFERENCE)?;
                push_reference(&mut refs, path, line_number, TrackKind::Video)?;
            }
            "#EXT-X-MEDIA" => {
                let attrs = attributes(value)?;
                let kind = match attrs.get("TYPE") {
                    Some("AUDIO") => TrackKind::Audio,
                    Some("VIDEO") => TrackKind::Video,
                    Some("SUBTITLES") => TrackKind::Text,
                    Some("CLOSED-CAPTIONS") => continue,
                    _ => return Err(INVALID_PLAYLIST),
                };
                match attrs.get("URI") {
                    Some(path) => push_reference(&mut refs, path, line_number, kind)?,
                    None if kind == TrackKind::Text => return Err(INVALID_REFERENCE),
                    None => {}
                }
            }
            "#EXT-X-SESSION-KEY" => {
                if let Some(uri) = attributes(value)?.get("URI") {
                    key_uris.insert(uri.to_owned());
                }
            }
            _ if !line.starts_with('#') => {
                let kind = variant.take().ok_or("hls-ambiguous-playlist")?;
                push_reference(&mut refs, line, line_number, kind)?;
            }
            _ => {}
        }
    }
    if variant.is_some() || refs.is_empty() || refs.iter().any(|item| key_uris.contains(&item.path))
    {
        return Err(INVALID_REFERENCE);
    }
    Ok(Playlist::Master(refs))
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
    kid: Option<String>,
    system: Option<String>,
}

fn common<T: PartialEq>(mut values: impl Iterator<Item = T>) -> Option<T> {
    let first = values.next()?;
    values.all(|value| first == value).then_some(first)
}

struct Declaration {
    scheme: Option<Protection>,
    kid: Option<String>,
    drms: BTreeSet<String>,
    whole_resource: bool,
}

impl Declaration {
    fn from_keys(keys: &BTreeMap<String, Key>) -> Self {
        Self {
            scheme: if keys.is_empty() {
                Some(Protection::Clear)
            } else {
                common(keys.values().map(|key| key.scheme)).flatten()
            },
            kid: common(keys.values().filter_map(|key| key.kid.as_ref())).cloned(),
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
        if self.kid != other.kid {
            self.kid = None;
        }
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
    init: Option<InitReference>,
    reason: Option<&'static str>,
    at_map: Option<Declaration>,
    at_segments: Option<Declaration>,
    previous_key_line: Option<usize>,
}

impl Association {
    fn new(line: usize, init: Result<InitReference, &'static str>) -> Self {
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

    fn target(
        self,
        media_ranges: &BTreeMap<&str, Vec<Option<Range>>>,
        key_uris: &BTreeSet<String>,
    ) -> Option<Target> {
        let mut declaration = self.at_segments?;
        if let Some(at_map) = self.at_map {
            if at_map.scheme != Some(Protection::Clear) && at_map.scheme != declaration.scheme {
                declaration.scheme = None;
            }
            // The segment key can change without a new initialization section.
            if at_map.kid != declaration.kid || declaration.scheme.is_none() {
                declaration.kid = None;
            }
            declaration.whole_resource |= at_map.whole_resource;
        } else if matches!(
            declaration.scheme,
            Some(Protection::Cbcs | Protection::Cenc)
        ) {
            declaration.scheme = None;
            declaration.kid = None;
        }

        let reason = self.reason.or_else(|| {
            let init = self.init.as_ref()?;
            if declaration.whole_resource {
                return Some(WHOLE_RESOURCE_ENCRYPTION);
            }
            if key_uris.contains(&init.path) {
                return Some("hls-init-reuses-key-uri");
            }
            let ranges = media_ranges.get(init.path.as_str())?;
            let Some((start, end)) = init.range else {
                return Some("hls-init-reuses-media-uri");
            };
            ranges
                .iter()
                .any(|range| {
                    range.is_none_or(|(media_start, media_end)| {
                        media_start <= end && start <= media_end
                    })
                })
                .then_some("hls-init-overlaps-media-range")
        });
        Some(Target {
            label: String::new(),
            line: self.line,
            kind: TrackKind::Unknown,
            scheme: declaration.scheme,
            kids: declaration.kid.into_iter().collect(),
            drms: declaration.drms.into_iter().collect(),
            init: self.init.filter(|_| reason.is_none()),
            reason,
        })
    }
}

fn bounded_range(value: &str, previous: Option<(&str, u128)>, path: &str) -> Option<Range> {
    let bytes = byte_range(value, previous, path).ok()?;
    Some((bytes.offset, bytes.offset.checked_add(bytes.length - 1)?))
}

fn initialization(value: &str) -> Result<InitReference, &'static str> {
    let attrs = attributes(value)?;
    let path = attrs
        .get("URI")
        .filter(|path| usable_reference(path))
        .ok_or(INVALID_REFERENCE)?;
    let range = attrs
        .get("BYTERANGE")
        .map(|value| bounded_range(value, None, path).ok_or("hls-init-range-unresolved"))
        .transpose()?;
    Ok(InitReference {
        bases: Vec::new(),
        path: path.into(),
        range,
    })
}

#[derive(Default)]
struct Media<'a> {
    groups: Vec<Association>,
    current: Option<usize>,
    pending_map: Option<(usize, Declaration)>,
    keys: BTreeMap<String, Key>,
    key_uris: BTreeSet<String>,
    systems: BTreeSet<String>,
    key_line: usize,
    segment_ranges: BTreeMap<&'a str, Vec<Option<Range>>>,
    previous_media_range: Option<(&'a str, u128)>,
    pending_range: Option<&'a str>,
    pending_duration: bool,
    ended: bool,
}

impl<'a> Media<'a> {
    fn key(&mut self, value: &str, line: usize) -> Result<(), &'static str> {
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
            kid: attrs
                .get("KEYID")
                .and_then(normalize_kid)
                .filter(|id| id != NULL_ID),
            system,
        };
        self.key_uris.insert(uri.into());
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

    fn map(&mut self, value: &str, line: usize) -> Result<(), &'static str> {
        let init = initialization(value);
        let existing = init.as_ref().ok().and_then(|init| {
            self.groups.iter().position(|group| {
                group
                    .init
                    .as_ref()
                    .is_some_and(|known| known.path == init.path && known.range == init.range)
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

    fn segment(&mut self, path: &'a str, line: usize) -> Result<(), &'static str> {
        if !std::mem::take(&mut self.pending_duration) || !usable_reference(path) {
            return Err(INVALID_PLAYLIST);
        }
        let range = self
            .pending_range
            .take()
            .and_then(|value| bounded_range(value, self.previous_media_range, path));
        self.previous_media_range = range.map(|(_, end)| (path, u128::from(end) + 1));
        self.segment_ranges.entry(path).or_default().push(range);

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

    fn line(&mut self, line: &'a str, number: usize) -> Result<(), &'static str> {
        if self.ended && (!line.starts_with('#') || line.starts_with("#EXT")) {
            return Err(INVALID_PLAYLIST);
        }
        let (tag, value) = tag_value(line);
        match tag {
            "#EXT-X-KEY" => self.key(value, number)?,
            "#EXT-X-MAP" => self.map(value, number)?,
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
            "#EXT-X-BYTERANGE" => {
                if self.pending_range.replace(value).is_some() {
                    return Err(INVALID_PLAYLIST);
                }
            }
            "#EXT-X-PART" | "#EXT-X-PRELOAD-HINT" | "#EXT-X-SKIP" => {
                return Err("hls-partial-playlist-unsupported");
            }
            _ if !line.starts_with('#') => self.segment(line, number)?,
            _ => {}
        }
        Ok(())
    }

    fn finish(self) -> Result<Playlist, &'static str> {
        if !self.ended {
            return Err("hls-live-playlist-unsupported");
        }
        if self.pending_duration || self.pending_range.is_some() || self.segment_ranges.is_empty() {
            return Err(INVALID_PLAYLIST);
        }
        let targets = self
            .groups
            .into_iter()
            .filter_map(|group| group.target(&self.segment_ranges, &self.key_uris))
            .enumerate()
            .map(|(i, mut target)| {
                target.label = format!("hls-init-{}", i + 1);
                target
            })
            .collect();
        Ok(Playlist::Media(targets))
    }
}

pub(super) fn parse(bytes: &[u8]) -> Result<Playlist, &'static str> {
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
    if lines.clone().any(|(_, line)| master_tag(tag_value(line).0)) {
        return master(lines);
    }
    let mut media = Media::default();
    for (number, line) in lines {
        media.line(line, number)?;
    }
    media.finish()
}

#[cfg(test)]
mod tests;
