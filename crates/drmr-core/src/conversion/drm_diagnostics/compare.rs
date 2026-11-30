//! Versioned comparisons for bounded manifest and initialization observations.

use super::{
    Check, DiagnosticReport, DiagnosticStatus, MAX_TARGETS, SCOPE, Signaling, TrackReport,
    known_scheme, normalize_kid,
};
use crate::{
    conversion::{ConversionError, dash::MAX_TRACKS},
    inspection::{InputFormat, Protection, TrackKind},
};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const VERSION: u8 = 1;
const ZERO_KID: &str = "00000000-0000-0000-0000-000000000000";
const INVALID_CURRENT: ConversionError = ConversionError("drm-diagnostic-current-invalid");
const INVALID_BASELINE: ConversionError = ConversionError("drm-diagnostic-baseline-invalid");
const INVALID_EXPECTATIONS: ConversionError =
    ConversionError("drm-diagnostic-expectations-invalid");

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ComparisonStatus {
    Match,
    Incomplete,
    Mismatch,
}

impl ComparisonStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Match => "match",
            Self::Mismatch => "mismatch",
            Self::Incomplete => "incomplete",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DriftField {
    Format,
    TrackAdded,
    TrackRemoved,
    TrackKind,
    DeclaredScheme,
    InitializationScheme,
    DeclaredKeyIds,
    InitializationKeyIds,
    DeclaredSystemIds,
    InitializationSystemIds,
    Evidence,
}

impl DriftField {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Format => "format",
            Self::TrackAdded => "track-added",
            Self::TrackRemoved => "track-removed",
            Self::TrackKind => "track-kind",
            Self::DeclaredScheme => "declared-scheme",
            Self::InitializationScheme => "initialization-scheme",
            Self::DeclaredKeyIds => "declared-key-ids",
            Self::InitializationKeyIds => "initialization-key-ids",
            Self::DeclaredSystemIds => "declared-system-ids",
            Self::InitializationSystemIds => "initialization-system-ids",
            Self::Evidence => "evidence",
        }
    }

    /// Only signaling changes can be authorized by explicit expectations.
    pub const fn is_signaling(self) -> bool {
        matches!(
            self,
            Self::DeclaredScheme
                | Self::InitializationScheme
                | Self::DeclaredKeyIds
                | Self::InitializationKeyIds
                | Self::DeclaredSystemIds
                | Self::InitializationSystemIds
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Difference {
    pub field: DriftField,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ComparisonReport {
    pub schema_version: u8,
    pub status: ComparisonStatus,
    pub differences: Vec<Difference>,
}

impl ComparisonReport {
    fn new() -> Self {
        Self {
            schema_version: VERSION,
            status: ComparisonStatus::Match,
            differences: Vec::new(),
        }
    }

    fn record(&mut self, track_id: Option<&str>, field: DriftField, status: ComparisonStatus) {
        self.status = self.status.max(status);
        let difference = Difference {
            field,
            track_id: track_id.map(str::to_owned),
        };
        if !self.differences.contains(&difference) {
            self.differences.push(difference);
        }
    }

    fn drift(&mut self, track_id: Option<&str>, field: DriftField) {
        self.record(track_id, field, ComparisonStatus::Mismatch);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expectations {
    #[serde(deserialize_with = "version_one")]
    pub schema_version: u8,
    pub format: InputFormat,
    pub tracks: Vec<ExpectedTrack>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedTrack {
    pub id: String,
    pub kind: TrackKind,
    pub scheme: Protection,
    #[serde(deserialize_with = "required_nullable_kid")]
    pub default_kid: Option<String>,
    pub declared_system_ids: Vec<String>,
    pub initialization_system_ids: Vec<String>,
}

fn version_one<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u8, D::Error> {
    let version = u8::deserialize(deserializer)?;
    if version == VERSION {
        Ok(version)
    } else {
        Err(serde::de::Error::custom(
            "unsupported DRM expectation version",
        ))
    }
}

fn required_nullable_kid<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(deserializer)
}

/// Compare version 1 diagnostics by structural target ID and observed signaling.
pub fn compare(
    current: &DiagnosticReport,
    baseline: &DiagnosticReport,
) -> Result<ComparisonReport, ConversionError> {
    let actual = diagnostic_index(current, INVALID_CURRENT)?;
    let reference = diagnostic_index(baseline, INVALID_BASELINE)?;
    let mut result = ComparisonReport::new();
    if current.format != baseline.format {
        result.drift(None, DriftField::Format);
    }
    assess_evidence(current, false, &mut result);
    assess_evidence(baseline, false, &mut result);
    if current.format != baseline.format {
        return Ok(result);
    }

    for (&id, prior) in &reference {
        let Some(now) = actual.get(id) else {
            result.drift(Some(id), DriftField::TrackRemoved);
            continue;
        };
        compare_kind(&mut result, id, prior.kind, now.kind);
        compare_signaling(
            &mut result,
            id,
            Side::Declaration,
            Signal::observed(
                &prior.declaration,
                coverage(baseline.format, prior) == Coverage::HlsDefaultKid,
            ),
            Signal::observed(
                &now.declaration,
                coverage(current.format, now) == Coverage::HlsDefaultKid,
            ),
        );
        if let (Some(prior), Some(now)) = (&prior.initialization, &now.initialization) {
            compare_signaling(
                &mut result,
                id,
                Side::Initialization,
                Signal::observed(prior, false),
                Signal::observed(now, false),
            );
        }
    }
    report_additions(&actual, &reference, &mut result);
    Ok(result)
}

/// Require the current diagnosis to substantiate a complete explicit expectation.
pub fn check_expectations(
    current: &DiagnosticReport,
    expect: &Expectations,
) -> Result<ComparisonReport, ConversionError> {
    let actual = diagnostic_index(current, INVALID_CURRENT)?;
    let reference = expectations_index(expect)?;
    let mut result = ComparisonReport::new();
    if current.format != expect.format {
        result.drift(None, DriftField::Format);
    }
    assess_evidence(current, true, &mut result);
    if current.format != expect.format {
        return Ok(result);
    }
    for (&id, expected) in &reference {
        let Some(now) = actual.get(id) else {
            result.drift(Some(id), DriftField::TrackRemoved);
            continue;
        };
        compare_kind(&mut result, id, expected.kind, now.kind);
        for (side, signal, systems) in [
            (
                Side::Declaration,
                Some(&now.declaration),
                expected.declared_system_ids.as_slice(),
            ),
            (
                Side::Initialization,
                now.initialization.as_ref(),
                expected.initialization_system_ids.as_slice(),
            ),
        ] {
            if let Some(signal) = signal {
                compare_signaling(
                    &mut result,
                    id,
                    side,
                    Signal {
                        scheme: Some(expected.scheme),
                        key_ids: Some(expected.default_kid.as_slice()),
                        system_ids: systems,
                    },
                    Signal::observed(signal, false),
                );
            }
        }
    }
    report_additions(&actual, &reference, &mut result);
    Ok(result)
}

fn report_additions<T>(
    actual: &BTreeMap<&str, &TrackReport>,
    reference: &BTreeMap<&str, &T>,
    result: &mut ComparisonReport,
) {
    for &id in actual.keys().filter(|id| !reference.contains_key(*id)) {
        result.drift(Some(id), DriftField::TrackAdded);
    }
}

fn compare_kind(result: &mut ComparisonReport, id: &str, expected: TrackKind, current: TrackKind) {
    if expected != TrackKind::Unknown && current != TrackKind::Unknown && expected != current {
        result.drift(Some(id), DriftField::TrackKind);
    }
}

#[derive(Clone, Copy)]
enum Side {
    Declaration,
    Initialization,
}

#[derive(Clone, Copy)]
struct Signal<'a> {
    scheme: Option<Protection>,
    key_ids: Option<&'a [String]>,
    system_ids: &'a [String],
}

impl<'a> Signal<'a> {
    fn observed(signaling: &'a Signaling, known_absence: bool) -> Self {
        let scheme = signaling.scheme.filter(|scheme| known_scheme(*scheme));
        let key_ids =
            (known_absence || !signaling.key_ids.is_empty() || scheme == Some(Protection::Clear))
                .then_some(signaling.key_ids.as_slice());
        Self {
            scheme,
            key_ids,
            system_ids: &signaling.system_ids,
        }
    }
}

fn compare_signaling(
    result: &mut ComparisonReport,
    id: &str,
    side: Side,
    expected: Signal<'_>,
    current: Signal<'_>,
) {
    let [scheme, key_ids, system_ids] = match side {
        Side::Declaration => [
            DriftField::DeclaredScheme,
            DriftField::DeclaredKeyIds,
            DriftField::DeclaredSystemIds,
        ],
        Side::Initialization => [
            DriftField::InitializationScheme,
            DriftField::InitializationKeyIds,
            DriftField::InitializationSystemIds,
        ],
    };
    if let (Some(expected), Some(current)) = (expected.scheme, current.scheme)
        && expected != current
    {
        result.drift(Some(id), scheme);
    }
    if let (Some(expected), Some(current)) = (expected.key_ids, current.key_ids)
        && !same_set(expected, current)
    {
        result.drift(Some(id), key_ids);
    }
    if !same_set(expected.system_ids, current.system_ids) {
        result.drift(Some(id), system_ids);
    }
}

fn same_set(left: &[String], right: &[String]) -> bool {
    left.iter().collect::<BTreeSet<_>>() == right.iter().collect::<BTreeSet<_>>()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Coverage {
    Complete,
    HlsDefaultKid,
    Incomplete,
    Mismatch,
}

fn coverage(format: InputFormat, track: &TrackReport) -> Coverage {
    if track.scheme_check == Check::Mismatch || track.key_id_check == Check::Mismatch {
        return Coverage::Mismatch;
    }
    let (Some(scheme), Some(initialization)) = (
        track
            .declaration
            .scheme
            .filter(|scheme| known_scheme(*scheme)),
        &track.initialization,
    ) else {
        return Coverage::Incomplete;
    };
    if track.kind == TrackKind::Unknown
        || track.scheme_check != Check::Match
        || initialization.scheme != Some(scheme)
    {
        return Coverage::Incomplete;
    }
    let declared = track.declaration.key_ids.as_slice();
    let observed = initialization.key_ids.as_slice();
    let findings = track.findings.as_slice();
    match (scheme, track.key_id_check, declared, observed, findings) {
        (Protection::Clear, Check::NotApplicable, [], [], []) => Coverage::Complete,
        (Protection::Clear, ..) => Coverage::Incomplete,
        (_, Check::Match, [declared], [observed], [])
            if declared == observed && observed != ZERO_KID =>
        {
            Coverage::Complete
        }
        (_, Check::Unchecked, [], [observed], [finding])
            if format == InputFormat::Hls
                && observed != ZERO_KID
                && finding == "default-kid-not-declared" =>
        {
            Coverage::HlsDefaultKid
        }
        _ => Coverage::Incomplete,
    }
}

fn assess_evidence(
    diagnostic: &DiagnosticReport,
    explicit_expected_kid: bool,
    result: &mut ComparisonReport,
) {
    let mut missing_hls_default = false;
    let mut mismatch = false;
    let mut incomplete = diagnostic.tracks.is_empty() || !diagnostic.findings.is_empty();
    if incomplete {
        result.record(None, DriftField::Evidence, ComparisonStatus::Incomplete);
    }
    for track in &diagnostic.tracks {
        let status = match coverage(diagnostic.format, track) {
            Coverage::Complete => continue,
            Coverage::HlsDefaultKid => {
                missing_hls_default = true;
                if !explicit_expected_kid {
                    result.status = result.status.max(ComparisonStatus::Incomplete);
                }
                continue;
            }
            Coverage::Incomplete => {
                incomplete = true;
                ComparisonStatus::Incomplete
            }
            Coverage::Mismatch => {
                mismatch = true;
                ComparisonStatus::Mismatch
            }
        };
        result.record(Some(&track.id), DriftField::Evidence, status);
    }
    // An inconsistent or incomplete saved report must also fail when its
    // top-level status cannot be accounted for by the track details.
    match diagnostic.status {
        DiagnosticStatus::Mismatch if !mismatch => {
            result.record(None, DriftField::Evidence, ComparisonStatus::Mismatch);
        }
        DiagnosticStatus::Incomplete if !incomplete && !missing_hls_default && !mismatch => {
            result.record(None, DriftField::Evidence, ComparisonStatus::Incomplete);
        }
        _ => (),
    }
}

fn diagnostic_index(
    report: &DiagnosticReport,
    error: ConversionError,
) -> Result<BTreeMap<&str, &TrackReport>, ConversionError> {
    if report.schema_version != VERSION || report.scope != SCOPE {
        return Err(error);
    }
    let indexed = index_tracks(report.format, &report.tracks, |track| &track.id, error)?;
    for track in indexed.values() {
        for signal in std::iter::once(&track.declaration).chain(track.initialization.iter()) {
            if !valid_ids(&signal.key_ids) || !valid_ids(&signal.system_ids) {
                return Err(error);
            }
        }
    }
    Ok(indexed)
}

fn expectations_index(
    expect: &Expectations,
) -> Result<BTreeMap<&str, &ExpectedTrack>, ConversionError> {
    if expect.schema_version != VERSION || expect.tracks.is_empty() {
        return Err(INVALID_EXPECTATIONS);
    }
    let indexed = index_tracks(
        expect.format,
        &expect.tracks,
        |track| &track.id,
        INVALID_EXPECTATIONS,
    )?;
    for track in indexed.values() {
        let valid_kid = match (track.scheme, &track.default_kid) {
            (Protection::Clear, None) => true,
            (Protection::Clear, Some(_)) | (_, None) => false,
            (_, Some(kid)) => uuid(kid) && kid != ZERO_KID,
        };
        if track.kind == TrackKind::Unknown
            || !known_scheme(track.scheme)
            || !valid_kid
            || !valid_ids(&track.declared_system_ids)
            || !valid_ids(&track.initialization_system_ids)
        {
            return Err(INVALID_EXPECTATIONS);
        }
    }
    Ok(indexed)
}

fn valid_ids(values: &[String]) -> bool {
    values.iter().all(|value| uuid(value))
}

fn uuid(value: &str) -> bool {
    value.len() == 36 && normalize_kid(value).as_deref() == Some(value)
}

fn index_tracks<T>(
    format: InputFormat,
    tracks: &[T],
    id: impl Fn(&T) -> &str,
    error: ConversionError,
) -> Result<BTreeMap<&str, &T>, ConversionError> {
    if format == InputFormat::Mp4 || tracks.len() > MAX_TARGETS {
        return Err(error);
    }
    let mut indexed = BTreeMap::new();
    for track in tracks {
        let id = id(track);
        if !structural_label(format, id) || indexed.insert(id, track).is_some() {
            return Err(error);
        }
    }
    Ok(indexed)
}

fn structural_label(format: InputFormat, id: &str) -> bool {
    fn number(text: &str) -> Option<usize> {
        if text.len() <= 4 && text.bytes().all(|byte| byte.is_ascii_digit()) {
            return text.parse().ok();
        }
        None
    }

    match format {
        InputFormat::Dash => id
            .strip_prefix("dash-")
            .is_some_and(|raw| raw.len() == 4 && number(raw).is_some_and(|n| n < MAX_TRACKS)),
        InputFormat::Hls => {
            let init_label = if let Some((group, init)) = id.split_once('/') {
                let valid_group = group.strip_prefix("playlist-").is_some_and(|raw| {
                    raw.len() == 3 && number(raw).is_some_and(|n| (1..=MAX_TARGETS).contains(&n))
                });
                if !valid_group {
                    return false;
                }
                init
            } else {
                id
            };
            init_label.strip_prefix("hls-init-").is_some_and(|raw| {
                !raw.starts_with('0') && number(raw).is_some_and(|n| (1..=MAX_TARGETS).contains(&n))
            })
        }
        InputFormat::Mp4 => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD_KID: &str = "11112222-3333-4444-aaaa-555566667777";
    const NEW_KID: &str = "88889999-aaaa-bbbb-cccc-ddddeeeeffff";
    const WIDEVINE: &str = "edef8ba9-79d6-4ace-a3c8-27dcd51d21ed";
    const PLAYREADY: &str = "9a04f079-9840-4286-ab92-e65be0885f95";
    const FAIRPLAY: &str = "94ce86fb-07ff-4f43-adb8-93d2fa968ca2";

    fn report(format: InputFormat, id: &str) -> DiagnosticReport {
        let signaling = Signaling {
            scheme: Some(Protection::Cenc),
            key_ids: vec![OLD_KID.into()],
            system_ids: vec![WIDEVINE.into(), PLAYREADY.into()],
        };
        DiagnosticReport {
            schema_version: 1,
            scope: "manifest-initialization".into(),
            format,
            status: DiagnosticStatus::Consistent,
            tracks: vec![TrackReport {
                id: id.into(),
                line: 2,
                kind: TrackKind::Video,
                declaration: signaling.clone(),
                initialization: Some(signaling),
                scheme_check: Check::Match,
                key_id_check: Check::Match,
                findings: Vec::new(),
            }],
            findings: Vec::new(),
            metadata_sha256: None,
            media_verified: false,
            license_playback_verified: false,
        }
    }

    fn expected(report: &DiagnosticReport, kid: Option<&str>) -> Expectations {
        let track = &report.tracks[0];
        Expectations {
            schema_version: 1,
            format: report.format,
            tracks: vec![ExpectedTrack {
                id: track.id.clone(),
                kind: track.kind,
                scheme: track.declaration.scheme.unwrap(),
                default_kid: kid.map(str::to_owned),
                declared_system_ids: track.declaration.system_ids.clone(),
                initialization_system_ids: track
                    .initialization
                    .as_ref()
                    .unwrap()
                    .system_ids
                    .clone(),
            }],
        }
    }

    #[test]
    fn ignores_line_order_digest_and_system_id_order() {
        let mut baseline = report(InputFormat::Dash, "dash-0000");
        let mut second = baseline.tracks[0].clone();
        second.id = "dash-0001".into();
        baseline.tracks.push(second);
        let mut current = baseline.clone();
        current.tracks.reverse();
        current.tracks[0].line = 35;
        current.tracks[0].declaration.system_ids.reverse();
        current.tracks[1]
            .initialization
            .as_mut()
            .unwrap()
            .system_ids
            .reverse();
        current.metadata_sha256 = Some("0".repeat(64));
        assert_eq!(
            compare(&current, &baseline).unwrap(),
            ComparisonReport {
                schema_version: 1,
                status: ComparisonStatus::Match,
                differences: vec![],
            }
        );
    }

    #[test]
    fn reports_each_signaling_change_and_compares_explicit_expectations() {
        let baseline = report(InputFormat::Dash, "dash-0000");
        let mut current = baseline.clone();
        let track = &mut current.tracks[0];
        track.declaration = Signaling {
            scheme: Some(Protection::Cbcs),
            key_ids: vec![NEW_KID.into()],
            system_ids: vec![FAIRPLAY.into()],
        };
        track.initialization = Some(Signaling {
            system_ids: vec![WIDEVINE.into()],
            ..track.declaration.clone()
        });

        let comparison = compare(&current, &baseline).unwrap();
        assert_eq!(comparison.status, ComparisonStatus::Mismatch);
        assert!(comparison.differences.iter().all(|drift| {
            drift.track_id.as_deref() == Some("dash-0000") && drift.field.is_signaling()
        }));
        for field in [
            DriftField::DeclaredScheme,
            DriftField::InitializationScheme,
            DriftField::DeclaredKeyIds,
            DriftField::InitializationKeyIds,
            DriftField::DeclaredSystemIds,
            DriftField::InitializationSystemIds,
        ] {
            assert!(
                comparison
                    .differences
                    .iter()
                    .any(|drift| drift.field == field)
            );
        }
        let mut expect = expected(&current, Some(NEW_KID));
        assert_eq!(
            check_expectations(&current, &expect).unwrap().status,
            ComparisonStatus::Match
        );
        expect.tracks[0].initialization_system_ids = vec![FAIRPLAY.into()];
        let result = check_expectations(&current, &expect).unwrap();
        assert_eq!(result.status, ComparisonStatus::Mismatch);
        assert_eq!(
            result.differences[0].field,
            DriftField::InitializationSystemIds
        );
    }

    #[test]
    fn reports_format_kind_added_and_removed_tracks() {
        let mut baseline = report(InputFormat::Dash, "dash-0000");
        let mut current = baseline.clone();
        current.tracks[0].kind = TrackKind::Audio;
        baseline
            .tracks
            .push(report(InputFormat::Dash, "dash-0001").tracks[0].clone());
        current
            .tracks
            .push(report(InputFormat::Dash, "dash-0002").tracks[0].clone());
        let result = compare(&current, &baseline).unwrap();
        assert_eq!(result.status, ComparisonStatus::Mismatch);
        assert_eq!(result.differences.len(), 3);
        for (id, field) in [
            ("dash-0000", DriftField::TrackKind),
            ("dash-0001", DriftField::TrackRemoved),
            ("dash-0002", DriftField::TrackAdded),
        ] {
            assert!(
                result
                    .differences
                    .iter()
                    .any(|item| { item.track_id.as_deref() == Some(id) && item.field == field })
            );
        }
        let hls = report(InputFormat::Hls, "hls-init-1");
        assert_eq!(
            compare(&hls, &baseline).unwrap().differences[0].field,
            DriftField::Format
        );
    }

    #[test]
    fn accepts_an_observed_hls_default_kid_only_when_explicitly_expected() {
        let mut current = report(InputFormat::Hls, "playlist-001/hls-init-1");
        current.status = DiagnosticStatus::Incomplete;
        current.tracks[0].declaration.key_ids.clear();
        current.tracks[0].key_id_check = Check::Unchecked;
        current.tracks[0].findings = vec!["default-kid-not-declared".into()];
        let comparison = compare(&current, &current).unwrap();
        assert_eq!(comparison.status, ComparisonStatus::Incomplete);
        assert_eq!(comparison.differences, Vec::<Difference>::new());
        let mut rotated = current.clone();
        rotated.tracks[0].initialization.as_mut().unwrap().key_ids = vec![NEW_KID.into()];
        let comparison = compare(&rotated, &current).unwrap();
        assert_eq!(comparison.status, ComparisonStatus::Mismatch);
        assert_eq!(
            comparison.differences,
            [Difference {
                field: DriftField::InitializationKeyIds,
                track_id: Some("playlist-001/hls-init-1".into()),
            }]
        );
        assert_eq!(
            check_expectations(&rotated, &expected(&rotated, Some(NEW_KID)))
                .unwrap()
                .status,
            ComparisonStatus::Match
        );
        let expect = expected(&current, Some(OLD_KID));
        assert_eq!(
            check_expectations(&current, &expect).unwrap().status,
            ComparisonStatus::Match
        );
        let wrong = expected(&current, Some(NEW_KID));
        let result = check_expectations(&current, &wrong).unwrap();
        assert_eq!(result.status, ComparisonStatus::Mismatch);
        assert_eq!(
            result.differences[0].field,
            DriftField::InitializationKeyIds
        );
        current.tracks[0]
            .findings
            .push("initialization-evidence-missing".into());
        let result = check_expectations(&current, &expect).unwrap();
        assert_eq!(result.status, ComparisonStatus::Incomplete);
        assert!(
            result
                .differences
                .iter()
                .any(|item| item.field == DriftField::Evidence)
        );
    }

    #[test]
    fn incomplete_inputs_do_not_pass_and_untrusted_baseline_ids_are_rejected() {
        let baseline = report(InputFormat::Dash, "dash-0000");
        let mut current = baseline.clone();
        current.tracks[0].initialization = None;
        let result = compare(&current, &baseline).unwrap();
        assert_eq!(result.status, ComparisonStatus::Incomplete);
        assert_eq!(result.differences[0].field, DriftField::Evidence);
        current.tracks[0].id = "dash-https://example.invalid/token".into();
        assert_eq!(
            compare(&baseline, &current).unwrap_err().0,
            "drm-diagnostic-baseline-invalid"
        );
    }

    #[test]
    fn expectations_require_all_fields_and_a_supported_version() {
        let current = report(InputFormat::Hls, "hls-init-1");
        let expect = serde_json::to_value(expected(&current, Some(OLD_KID))).unwrap();
        let mut missing_kid = expect.clone();
        missing_kid["tracks"][0]
            .as_object_mut()
            .unwrap()
            .remove("default_kid");
        let mut unknown_field = expect.clone();
        unknown_field["tracks"][0]["license_url"] = serde_json::json!("discard");
        let mut version = expect.clone();
        version["schema_version"] = serde_json::json!(2);
        assert!(serde_json::from_value::<Expectations>(expect).is_ok());
        for invalid in [missing_kid, unknown_field, version] {
            assert!(serde_json::from_value::<Expectations>(invalid).is_err());
        }
    }

    #[test]
    fn explicit_null_default_kid_requires_confirmed_clear_signaling() {
        let mut current = report(InputFormat::Hls, "hls-init-1");
        let track = &mut current.tracks[0];
        track.declaration.scheme = Some(Protection::Clear);
        track.declaration.key_ids.clear();
        track.initialization = Some(track.declaration.clone());
        track.key_id_check = Check::NotApplicable;
        let expect = expected(&current, None);
        assert_eq!(
            check_expectations(&current, &expect).unwrap().status,
            ComparisonStatus::Match
        );
        current.tracks[0].declaration.scheme = None;
        assert_eq!(
            check_expectations(&current, &expect).unwrap().status,
            ComparisonStatus::Incomplete
        );
    }
}
