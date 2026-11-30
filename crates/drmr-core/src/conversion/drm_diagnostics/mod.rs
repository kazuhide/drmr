//! Compare DRM declarations with bounded initialization metadata.

pub mod compare;
mod dash;
pub mod guidance;
mod hls;
pub mod playback;
mod reader;

use super::{ConversionError, Converter};
use crate::inspection::{self, InputFormat, Inspection, Track};
use crate::source::FetchPolicy;
use reader::{Location, Reader};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

use crate::inspection::{Protection, TrackKind};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct InitReference {
    pub(super) bases: Vec<String>,
    pub(super) path: String,
    pub(super) range: Option<(u64, u64)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Target {
    pub(super) label: String,
    pub(super) line: usize,
    pub(super) kind: TrackKind,
    pub(super) scheme: Option<Protection>,
    pub(super) kids: Vec<String>,
    pub(super) drms: Vec<String>,
    pub(super) init: Option<InitReference>,
    pub(super) reason: Option<&'static str>,
}

fn normalize_kid(value: &str) -> Option<String> {
    let value = value.trim();
    let value = value
        .get(..9)
        .filter(|prefix| prefix.eq_ignore_ascii_case("urn:uuid:"))
        .map_or(value, |_| &value[9..]);
    let value = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
        .unwrap_or(value);
    let digits = match value.len() {
        32 if value.bytes().all(|byte| byte.is_ascii_hexdigit()) => value.to_ascii_lowercase(),
        36 if value.bytes().enumerate().all(|(position, byte)| {
            if matches!(position, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        }) =>
        {
            value.to_ascii_lowercase().replace('-', "")
        }
        _ => return None,
    };
    Some(format!(
        "{}-{}-{}-{}-{}",
        &digits[..8],
        &digits[8..12],
        &digits[12..16],
        &digits[16..20],
        &digits[20..]
    ))
}

const MAX_TARGETS: usize = 128;
const MAX_SYSTEM_IDS: usize = 64;
const MAX_HLS_ROLE_REFERENCES: usize = 131_072;
const SCOPE: &str = "manifest-initialization";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DiagnosticStatus {
    Consistent,
    Mismatch,
    Incomplete,
}

impl DiagnosticStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Consistent => "consistent",
            Self::Mismatch => "mismatch",
            Self::Incomplete => "incomplete",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Check {
    Match,
    Mismatch,
    Unchecked,
    NotApplicable,
}

impl Check {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Match => "match",
            Self::Mismatch => "mismatch",
            Self::Unchecked => "unchecked",
            Self::NotApplicable => "not-applicable",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signaling {
    pub scheme: Option<Protection>,
    pub key_ids: Vec<String>,
    /// DRM system identifiers from declarations or PSSH box headers, respectively.
    pub system_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrackReport {
    /// Structural position, independent of manifest IDs and paths.
    pub id: String,
    pub line: usize,
    pub kind: TrackKind,
    pub declaration: Signaling,
    pub initialization: Option<Signaling>,
    pub scheme_check: Check,
    pub key_id_check: Check,
    pub findings: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiagnosticReport {
    pub schema_version: u8,
    pub scope: String,
    pub format: InputFormat,
    pub status: DiagnosticStatus,
    pub tracks: Vec<TrackReport>,
    pub findings: Vec<String>,
    /// Digest of the exact inspected manifest and movie metadata, in traversal order.
    pub metadata_sha256: Option<String>,
    pub media_verified: bool,
    pub license_playback_verified: bool,
}

impl Converter {
    /// Compare a local DASH or HLS manifest with initialization metadata within its directory.
    pub fn verify_drm(&self, path: &Path) -> Result<DiagnosticReport, ConversionError> {
        self.backend.check_cancelled()?;
        let (mut reader, location) = Reader::local(path, self.backend.stop.clone())?;
        let report = verify(&mut reader, &location)?;
        self.backend.check_cancelled()?;
        Ok(report)
    }

    /// Compare an HTTP(S) manifest using bounded manifest reads and exact MP4 byte ranges.
    pub fn verify_drm_url(
        &self,
        url: &str,
        policy: &FetchPolicy,
    ) -> Result<DiagnosticReport, ConversionError> {
        let mut policy = policy.clone();
        policy.max_total_bytes = policy.max_total_bytes.min(reader::MAX_TOTAL_MOVIE_BYTES);
        policy.max_total_resources = Some(policy.max_total_resources.unwrap_or(4096).min(4096));
        self.with_remote_metadata(url, &policy, |remote| {
            verify(
                &mut Reader::remote(remote, self.backend.stop.clone()),
                &Location::Remote(url.into()),
            )
        })
    }
}

fn verify(
    reader: &mut Reader<'_, '_>,
    source: &Location,
) -> Result<DiagnosticReport, ConversionError> {
    let (bytes, source) = reader.manifest(source, true)?;
    let format = inspection::format_hint(&bytes)
        .filter(|format| *format != InputFormat::Mp4)
        .ok_or(ConversionError("drm-diagnostics-manifest-required"))?;
    let mut report = DiagnosticReport {
        schema_version: 1,
        scope: SCOPE.into(),
        format,
        status: DiagnosticStatus::Incomplete,
        tracks: Vec::new(),
        findings: Vec::new(),
        metadata_sha256: None,
        media_verified: false,
        license_playback_verified: false,
    };
    let targets = if format == InputFormat::Dash {
        dash::targets_in(&bytes, &source).map(|targets| vec![(source, targets)])
    } else {
        hls_targets(reader, source, &bytes, &mut report.findings)
    };
    let targets = match targets {
        Ok(targets) => targets,
        Err(code) => {
            report.findings.push(code.into());
            return Ok(report);
        }
    };
    let count: usize = targets.iter().map(|(_, targets)| targets.len()).sum();
    if count == 0 || count > MAX_TARGETS {
        report.findings.push(if count == 0 {
            "diagnostic-targets-missing".into()
        } else {
            "diagnostic-target-limit".into()
        });
        return Ok(report);
    }
    let mut cache = BTreeMap::new();
    for (location, targets) in targets {
        for target in targets {
            reader.check_cancelled()?;
            report
                .tracks
                .push(check_target(reader, &location, format, target, &mut cache));
        }
    }
    if report.findings.is_empty() && report.tracks.iter().all(|t| t.initialization.is_some()) {
        report.metadata_sha256 = Some(reader.digest());
    }
    report.status = status(&report);
    Ok(report)
}

fn hls_targets(
    reader: &mut Reader<'_, '_>,
    source: Location,
    bytes: &[u8],
    findings: &mut Vec<String>,
) -> Result<Vec<(Location, Vec<Target>)>, &'static str> {
    use hls::Playlist;
    let (mut playlists, master_roles) = match hls::parse_with_reference_ids(bytes, |reference| {
        Reader::reference_id(&source, &[], reference)
    })? {
        Playlist::Media(targets, _) => return Ok(vec![(source, targets)]),
        Playlist::Master(playlists, roles) => (playlists, roles),
    };
    playlists.sort_by_key(|playlist| playlist.line);
    let mut groups = Vec::new();
    let mut role_count = master_roles.count();
    let mut all_roles = vec![master_roles];
    for (index, playlist) in playlists.into_iter().enumerate() {
        if let Some(identity) = Reader::reference_id(&source, &[], &playlist.path)
            && all_roles.iter().any(|roles| {
                roles
                    .initialization_conflict(&identity.alias, None)
                    .is_some()
            })
        {
            findings.push("hls-playlist-reference-overlaps-resource".into());
            continue;
        }
        let resolved = Reader::resolve(&source, &[], &playlist.path);
        let result = resolved.and_then(|location| {
            if location == source {
                return Err(ConversionError("hls-playlist-reference-cycle"));
            }
            reader.manifest(&location, false)
        });
        let (bytes, location) = match result {
            Ok(result) if result.1 != source => result,
            Ok(_) => {
                findings.push("hls-playlist-reference-cycle".into());
                continue;
            }
            Err(error) => {
                findings.push(error.0.into());
                continue;
            }
        };
        let (mut targets, roles) = match hls::parse_with_reference_ids(&bytes, |reference| {
            Reader::reference_id(&location, &[], reference)
        }) {
            Ok(Playlist::Media(targets, roles)) => (targets, roles),
            Ok(Playlist::Master(..)) => {
                findings.push("hls-nested-multivariant-playlist".into());
                continue;
            }
            Err(code @ "hls-variable-substitution-unsupported") => return Err(code),
            Err(code) => {
                findings.push(code.into());
                continue;
            }
        };
        role_count += roles.count();
        if role_count > MAX_HLS_ROLE_REFERENCES {
            return Err("hls-reference-limit");
        }
        all_roles.push(roles);
        for target in &mut targets {
            target.label = format!("playlist-{:03}/{}", index + 1, target.label);
            target.kind = playlist.kind;
        }
        groups.push((location, targets));
    }
    for (location, targets) in &mut groups {
        for target in targets {
            if let Some(init) = &target.init
                && let Some(identity) = Reader::reference_id(location, &init.bases, &init.path)
                && let Some(reason) = all_roles
                    .iter()
                    .find_map(|roles| roles.initialization_conflict(&identity.alias, init.range))
            {
                target.init = None;
                target.reason = Some(reason);
            }
        }
    }
    findings.sort();
    findings.dedup();
    Ok(groups)
}

struct Initializer {
    tracks: Vec<Track>,
    system_ids: Vec<String>,
}

impl Initializer {
    fn from_inspection(value: Inspection) -> Result<Self, ConversionError> {
        if value.drm_systems.len() > MAX_SYSTEM_IDS || value.tracks.len() > MAX_TARGETS {
            return Err(ConversionError("initialization-observation-limit"));
        }
        if value
            .tracks
            .iter()
            .any(|track| track.protection == Protection::Unknown)
        {
            return Err(ConversionError(
                "initialization-sample-protection-unconfirmed",
            ));
        }
        let mut system_ids: Vec<_> = value
            .drm_systems
            .iter()
            .filter_map(|system| match system.as_str() {
                "widevine" => Some("edef8ba9-79d6-4ace-a3c8-27dcd51d21ed".into()),
                "playready" => Some("9a04f079-9840-4286-ab92-e65be0885f95".into()),
                value => normalize_kid(value),
            })
            .collect();
        system_ids.sort();
        system_ids.dedup();
        Ok(Self {
            tracks: value.tracks,
            system_ids,
        })
    }
}

type MovieCache = BTreeMap<(Location, Option<(u64, u64)>), Result<Initializer, ConversionError>>;

fn check_target(
    reader: &mut Reader<'_, '_>,
    location: &Location,
    format: InputFormat,
    target: Target,
    cache: &mut MovieCache,
) -> TrackReport {
    let mut report = TrackReport {
        id: target.label,
        line: target.line,
        kind: target.kind,
        declaration: Signaling {
            scheme: target.scheme,
            key_ids: target.kids,
            system_ids: target.drms,
        },
        initialization: None,
        scheme_check: Check::Unchecked,
        key_id_check: Check::Unchecked,
        findings: target.reason.into_iter().map(str::to_owned).collect(),
    };
    let Some(initialization) = target.init else {
        report
            .findings
            .push("initialization-reference-unavailable".into());
        return report;
    };
    let observed = Reader::resolve(location, &initialization.bases, &initialization.path).and_then(
        |resolved| {
            if &resolved == location {
                return Err(ConversionError("invalid-initialization-reference"));
            }
            let (location, range) = (resolved, initialization.range);
            match cache.entry((location.clone(), range)).or_insert_with(|| {
                reader
                    .movie(&location, range)
                    .and_then(Initializer::from_inspection)
            }) {
                Ok(value) => observation(value, format, target.kind),
                Err(error) => Err(*error),
            }
        },
    );
    let (actual_kind, observation) = match observed {
        Ok(value) => value,
        Err(error) => {
            report.findings.push(error.0.into());
            return report;
        }
    };
    report.kind = actual_kind;
    report.scheme_check = compare(
        report
            .declaration
            .scheme
            .filter(|scheme| known_scheme(*scheme)),
        observation.scheme,
    );
    report.key_id_check = if report.declaration.scheme == Some(Protection::Clear)
        && observation.scheme == Some(Protection::Clear)
        && report.declaration.key_ids.is_empty()
    {
        Check::NotApplicable
    } else {
        compare(
            single(&report.declaration.key_ids),
            single(&observation.key_ids),
        )
    };
    if report.scheme_check == Check::Unchecked {
        report.findings.push("scheme-unconfirmed".into());
    }
    if report.key_id_check == Check::Unchecked && target.reason.is_none() {
        report
            .findings
            .push(if report.declaration.key_ids.is_empty() {
                "default-kid-not-declared".into()
            } else {
                "initialization-default-kid-unconfirmed".into()
            });
    }
    report.initialization = Some(observation);
    report
}

fn observation(
    value: &Initializer,
    format: InputFormat,
    kind: TrackKind,
) -> Result<(TrackKind, Signaling), ConversionError> {
    if format == InputFormat::Hls && value.tracks.len() != 1 {
        return Err(ConversionError("initialization-track-ambiguous"));
    }
    let mut candidates = value.tracks.iter().filter(|track| {
        kind == TrackKind::Unknown || matches!(track.kind, TrackKind::Unknown) || track.kind == kind
    });
    let track = candidates
        .next()
        .ok_or(ConversionError("initialization-track-missing"))?;
    if candidates.next().is_some() || track.kind == TrackKind::Unknown {
        return Err(ConversionError("initialization-track-ambiguous"));
    }
    Ok((
        track.kind,
        Signaling {
            scheme: Some(track.protection).filter(|scheme| known_scheme(*scheme)),
            key_ids: track
                .key_ids
                .iter()
                .filter_map(|kid| normalize_kid(kid))
                .filter(|kid| {
                    kid != "00000000-0000-0000-0000-000000000000" && known_scheme(track.protection)
                })
                .collect(),
            system_ids: value.system_ids.clone(),
        },
    ))
}

fn known_scheme(value: Protection) -> bool {
    matches!(
        value,
        Protection::Clear
            | Protection::Cenc
            | Protection::Cbcs
            | Protection::Cens
            | Protection::Cbc1
    )
}

fn single(values: &[String]) -> Option<&str> {
    if let [value] = values {
        Some(value)
    } else {
        None
    }
}

fn compare<T: Eq>(declared: Option<T>, observed: Option<T>) -> Check {
    match (declared, observed) {
        (Some(left), Some(right)) if left == right => Check::Match,
        (Some(_), Some(_)) => Check::Mismatch,
        _ => Check::Unchecked,
    }
}

fn status(report: &DiagnosticReport) -> DiagnosticStatus {
    if report
        .tracks
        .iter()
        .any(|track| track.scheme_check == Check::Mismatch || track.key_id_check == Check::Mismatch)
    {
        DiagnosticStatus::Mismatch
    } else if report.findings.is_empty()
        && !report.tracks.is_empty()
        && report.tracks.iter().all(|track| {
            track.findings.is_empty()
                && track.scheme_check == Check::Match
                && matches!(track.key_id_check, Check::Match | Check::NotApplicable)
        })
    {
        DiagnosticStatus::Consistent
    } else {
        DiagnosticStatus::Incomplete
    }
}
