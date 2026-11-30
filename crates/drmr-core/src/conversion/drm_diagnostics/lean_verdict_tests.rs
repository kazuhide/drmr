use super::{
    Check, DiagnosticReport, DiagnosticStatus, SCOPE, Signaling, TrackReport,
    compare::{Expectations, ExpectedTrack, check_expectations},
    status,
};
use crate::inspection::{InputFormat, Protection, TrackKind};
use serde::Deserialize;
use std::collections::BTreeSet;

const OBSERVED_KID: &str = "11112222-3333-4444-aaaa-555566667777";
const OTHER_KID: &str = "88889999-aaaa-bbbb-cccc-ddddeeeeffff";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cases {
    status: Vec<StatusCase>,
    hls_default_kid: Vec<DefaultKidCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusCase {
    presentation_findings: bool,
    tracks: Vec<TrackFacts>,
    expected: DiagnosticStatus,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrackFacts {
    scheme: Check,
    kid: Check,
    findings: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DefaultKidCase {
    format: InputFormat,
    presentation_findings: bool,
    track_findings: Vec<String>,
    expected_kid_matches: bool,
    expected: String,
}

fn findings(present: bool) -> Vec<String> {
    if present {
        vec!["synthetic-finding".into()]
    } else {
        Vec::new()
    }
}

fn report(
    format: InputFormat,
    presentation_findings: bool,
    tracks: Vec<TrackReport>,
) -> DiagnosticReport {
    DiagnosticReport {
        schema_version: 1,
        scope: SCOPE.into(),
        format,
        status: DiagnosticStatus::Incomplete,
        tracks,
        findings: findings(presentation_findings),
        metadata_sha256: None,
        media_verified: false,
        license_playback_verified: false,
    }
}

#[test]
fn lean_conformance_diagnostic_verdicts() {
    let cases: Cases = crate::lean_conformance::read("verdicts");
    assert_eq!(cases.status.len(), 2 * (1 + 32 + 32 * 32));
    let mut seen = BTreeSet::new();
    for case in cases.status {
        assert!(case.tracks.len() <= 2);
        let facts: Vec<_> = case
            .tracks
            .iter()
            .map(|track| (track.scheme.as_str(), track.kid.as_str(), track.findings))
            .collect();
        assert!(seen.insert((case.presentation_findings, facts)));
        let tracks = case
            .tracks
            .iter()
            .enumerate()
            .map(|(index, track)| TrackReport {
                id: format!("hls-init-{}", index + 1),
                line: index + 1,
                kind: TrackKind::Video,
                declaration: Signaling {
                    scheme: None,
                    key_ids: Vec::new(),
                    system_ids: Vec::new(),
                },
                initialization: None,
                scheme_check: track.scheme,
                key_id_check: track.kid,
                findings: findings(track.findings),
            })
            .collect();
        let report = report(InputFormat::Hls, case.presentation_findings, tracks);
        assert_eq!(
            status(&report),
            case.expected,
            "presentation_findings={}, tracks={:?}",
            case.presentation_findings,
            case.tracks,
        );
    }
}

#[test]
fn lean_conformance_hls_default_kid_expectations() {
    let cases: Cases = crate::lean_conformance::read("verdicts");
    assert_eq!(cases.hls_default_kid.len(), 48);
    let mut seen = BTreeSet::new();
    for case in cases.hls_default_kid {
        assert!(seen.insert((
            case.format.as_str(),
            case.presentation_findings,
            case.track_findings.clone(),
            case.expected_kid_matches,
        )));
        let id = match case.format {
            InputFormat::Hls => "hls-init-1",
            InputFormat::Dash => "dash-0000",
            InputFormat::Mp4 => panic!("unexpected format in default KID case"),
        };
        let track = TrackReport {
            id: id.into(),
            line: 1,
            kind: TrackKind::Video,
            declaration: Signaling {
                scheme: Some(Protection::Cenc),
                key_ids: Vec::new(),
                system_ids: Vec::new(),
            },
            initialization: Some(Signaling {
                scheme: Some(Protection::Cenc),
                key_ids: vec![OBSERVED_KID.into()],
                system_ids: Vec::new(),
            }),
            scheme_check: Check::Match,
            key_id_check: Check::Unchecked,
            findings: case.track_findings.clone(),
        };
        let mut report = report(case.format, case.presentation_findings, vec![track]);
        report.status = status(&report);
        let expected_kid = if case.expected_kid_matches {
            OBSERVED_KID
        } else {
            OTHER_KID
        };
        let expect = Expectations {
            schema_version: 1,
            format: case.format,
            tracks: vec![ExpectedTrack {
                id: id.into(),
                kind: TrackKind::Video,
                scheme: Protection::Cenc,
                default_kid: Some(expected_kid.into()),
                declared_system_ids: Vec::new(),
                initialization_system_ids: Vec::new(),
            }],
        };
        let comparison = check_expectations(&report, &expect).unwrap();
        assert_eq!(comparison.status.as_str(), case.expected, "{case:?}");
    }
}
