//! Output setting names for supported DRM profiles evidenced by diagnostics.

use super::{Check, DiagnosticReport, DiagnosticStatus};
use crate::{
    conversion::{DrmSystem, signaling::validate_drm_profile},
    inspection::{InputFormat, OutputFormat, Protection, TargetProtection},
};
use serde::Serialize;
use std::{collections::BTreeSet, str::FromStr};

const WIDEVINE_ID: &str = "edef8ba9-79d6-4ace-a3c8-27dcd51d21ed";
const PLAYREADY_ID: &str = "9a04f079-9840-4286-ab92-e65be0885f95";
const FAIRPLAY_ID: &str = "94ce86fb-07ff-4f43-adb8-93d2fa968ca2";

/// Provider selection for configuration guidance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GuidanceSystem {
    Widevine,
    Playready,
    Fairplay,
}

impl GuidanceSystem {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Widevine => "widevine",
            Self::Playready => "playready",
            Self::Fairplay => "fairplay",
        }
    }

    fn from_system_id(id: &str) -> Option<Self> {
        match id {
            WIDEVINE_ID => Some(Self::Widevine),
            PLAYREADY_ID => Some(Self::Playready),
            FAIRPLAY_ID => Some(Self::Fairplay),
            _ => None,
        }
    }
}

impl FromStr for GuidanceSystem {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "widevine" => Ok(Self::Widevine),
            "playready" => Ok(Self::Playready),
            "fairplay" => Ok(Self::Fairplay),
            _ => Err("expected widevine, playready, or fairplay"),
        }
    }
}

impl From<GuidanceSystem> for DrmSystem {
    fn from(system: GuidanceSystem) -> Self {
        match system {
            GuidanceSystem::Widevine => Self::Widevine,
            GuidanceSystem::Playready => Self::PlayReady,
            GuidanceSystem::Fairplay => Self::FairPlay,
        }
    }
}

/// Whether one supported output profile can be suggested from the evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum GuidanceStatus {
    Available,
    SchemeUnresolved,
    DrmUnspecified,
    UnsupportedDrm,
    UnsupportedProfile,
    EvidenceMismatch,
}

impl GuidanceStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::SchemeUnresolved => "scheme-unresolved",
            Self::DrmUnspecified => "drm-unspecified",
            Self::UnsupportedDrm => "unsupported-drm",
            Self::UnsupportedProfile => "unsupported-profile",
            Self::EvidenceMismatch => "evidence-mismatch",
        }
    }
}

/// Supported manifest packaging identified by the diagnostic evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum GuidanceFormat {
    Dash,
    HlsFmp4,
}

impl GuidanceFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dash => "dash",
            Self::HlsFmp4 => "hls-fmp4",
        }
    }
}

impl From<GuidanceFormat> for OutputFormat {
    fn from(format: GuidanceFormat) -> Self {
        match format {
            GuidanceFormat::Dash => Self::Dash,
            GuidanceFormat::HlsFmp4 => Self::Hls,
        }
    }
}

/// Values for the existing `--output-format` and `--encryption` options.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct GuidanceProfile {
    pub format: GuidanceFormat,
    pub encryption: TargetProtection,
}

/// Schema-version-2 key-file fields for the default output.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum GuidanceField {
    #[serde(rename = "outputs.default.kid")]
    Kid,
    #[serde(rename = "outputs.default.key")]
    Key,
    #[serde(rename = "outputs.default.signaling.system")]
    SignalingSystem,
    #[serde(rename = "outputs.default.signaling.widevine_pssh")]
    WidevinePssh,
    #[serde(rename = "outputs.default.signaling.playready_license_url")]
    PlayreadyLicenseUrl,
    #[serde(rename = "outputs.default.signaling.fairplay")]
    Fairplay,
    #[serde(rename = "outputs.default.hls_key_uri")]
    HlsKeyUri,
}

impl GuidanceField {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Kid => "outputs.default.kid",
            Self::Key => "outputs.default.key",
            Self::SignalingSystem => "outputs.default.signaling.system",
            Self::WidevinePssh => "outputs.default.signaling.widevine_pssh",
            Self::PlayreadyLicenseUrl => "outputs.default.signaling.playready_license_url",
            Self::Fairplay => "outputs.default.signaling.fairplay",
            Self::HlsKeyUri => "outputs.default.hls_key_uri",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::Kid => "Output key identifier as 32 hexadecimal characters",
            Self::Key => "Output content key as 32 hexadecimal characters",
            Self::SignalingSystem => "Set to multi-drm",
            Self::WidevinePssh => {
                "Complete Widevine PSSH box in base64 or hexadecimal for the selected key identifier and scheme"
            }
            Self::PlayreadyLicenseUrl => "Operator-supplied PlayReady license URL",
            Self::Fairplay => "Set to true",
            Self::HlsKeyUri => "Operator-supplied FairPlay key identifier with the skd:// scheme",
        }
    }
}

/// Output profile and setting names derived solely from manifest and initialization evidence.
/// Provide conversion input keys separately from the output settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ConfigurationGuidance {
    pub status: GuidanceStatus,
    pub profile: Option<GuidanceProfile>,
    pub systems: Vec<GuidanceSystem>,
    pub required_fields: Vec<GuidanceField>,
}

impl ConfigurationGuidance {
    fn unavailable(status: GuidanceStatus, systems: Vec<GuidanceSystem>) -> Self {
        Self {
            status,
            profile: None,
            systems,
            required_fields: Vec::new(),
        }
    }
}

fn profile_from_report(report: &DiagnosticReport) -> Result<GuidanceProfile, GuidanceStatus> {
    if report.status == DiagnosticStatus::Mismatch
        || report.tracks.iter().any(|track| {
            track.scheme_check == Check::Mismatch || track.key_id_check == Check::Mismatch
        })
    {
        return Err(GuidanceStatus::EvidenceMismatch);
    }
    let format = match report.format {
        InputFormat::Dash => GuidanceFormat::Dash,
        InputFormat::Hls => GuidanceFormat::HlsFmp4,
        InputFormat::Mp4 => return Err(GuidanceStatus::UnsupportedProfile),
    };
    if report.tracks.is_empty() || !report.findings.is_empty() {
        return Err(GuidanceStatus::SchemeUnresolved);
    }
    let mut encryption = None;
    for track in &report.tracks {
        let declared = track.declaration.scheme;
        if declared == Some(Protection::HlsAes128) {
            return Err(GuidanceStatus::UnsupportedProfile);
        }
        let observed = track.initialization.as_ref().and_then(|init| init.scheme);
        if track.scheme_check != Check::Match || declared != observed {
            return Err(GuidanceStatus::SchemeUnresolved);
        }
        let current = match declared {
            Some(Protection::Clear) => continue,
            Some(Protection::Cenc) => TargetProtection::Cenc,
            Some(Protection::Cbcs) => TargetProtection::Cbcs,
            Some(Protection::Cens | Protection::Cbc1) => {
                return Err(GuidanceStatus::UnsupportedProfile);
            }
            _ => return Err(GuidanceStatus::SchemeUnresolved),
        };
        if encryption.is_some_and(|previous| previous != current) {
            return Err(GuidanceStatus::UnsupportedProfile);
        }
        encryption = Some(current);
    }
    Ok(GuidanceProfile {
        format,
        encryption: encryption.ok_or(GuidanceStatus::UnsupportedProfile)?,
    })
}

fn inferred_systems(report: &DiagnosticReport) -> (Vec<GuidanceSystem>, bool) {
    let mut systems = BTreeSet::new();
    let mut has_unsupported = false;
    for track in &report.tracks {
        if !matches!(
            track.declaration.scheme,
            Some(Protection::Cenc | Protection::Cbcs)
        ) {
            continue;
        }
        let ids = track.declaration.system_ids.iter().chain(
            track
                .initialization
                .iter()
                .flat_map(|init| &init.system_ids),
        );
        for id in ids {
            match GuidanceSystem::from_system_id(id) {
                Some(system) => {
                    systems.insert(system);
                }
                None => has_unsupported = true,
            }
        }
    }
    (systems.into_iter().collect(), has_unsupported)
}

/// Derive setting names for one supported output profile using the supplied metadata report.
pub fn configuration_guidance(
    report: &DiagnosticReport,
    requested: Option<GuidanceSystem>,
) -> ConfigurationGuidance {
    let profile = match profile_from_report(report) {
        Ok(profile) => profile,
        Err(status) => {
            return ConfigurationGuidance::unavailable(status, requested.into_iter().collect());
        }
    };
    let systems = if let Some(system) = requested {
        vec![system]
    } else {
        let (systems, has_unsupported) = inferred_systems(report);
        if has_unsupported {
            return ConfigurationGuidance::unavailable(GuidanceStatus::UnsupportedDrm, systems);
        }
        if systems.is_empty() {
            return ConfigurationGuidance::unavailable(GuidanceStatus::DrmUnspecified, systems);
        }
        systems
    };
    let providers: Vec<_> = systems.iter().copied().map(DrmSystem::from).collect();
    if validate_drm_profile(&providers, profile.format.into(), profile.encryption).is_err() {
        return ConfigurationGuidance::unavailable(GuidanceStatus::UnsupportedProfile, systems);
    }

    let mut required_fields = vec![
        GuidanceField::Kid,
        GuidanceField::Key,
        GuidanceField::SignalingSystem,
    ];
    for system in &systems {
        match system {
            GuidanceSystem::Widevine => required_fields.push(GuidanceField::WidevinePssh),
            GuidanceSystem::Playready => required_fields.push(GuidanceField::PlayreadyLicenseUrl),
            GuidanceSystem::Fairplay => {
                required_fields.extend([GuidanceField::Fairplay, GuidanceField::HlsKeyUri]);
            }
        }
    }
    ConfigurationGuidance {
        status: GuidanceStatus::Available,
        profile: Some(profile),
        systems,
        required_fields,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        conversion::drm_diagnostics::{Signaling, TrackReport},
        inspection::TrackKind,
    };

    fn report(format: InputFormat, scheme: Protection) -> DiagnosticReport {
        let signaling = Signaling {
            scheme: Some(scheme),
            key_ids: Vec::new(),
            system_ids: Vec::new(),
        };
        DiagnosticReport {
            schema_version: 1,
            scope: "manifest-initialization".into(),
            format,
            status: DiagnosticStatus::Incomplete,
            tracks: vec![TrackReport {
                id: "1".into(),
                line: 1,
                kind: TrackKind::Video,
                declaration: signaling.clone(),
                initialization: Some(signaling),
                scheme_check: Check::Match,
                key_id_check: Check::Unchecked,
                findings: vec!["default-kid-not-declared".into()],
            }],
            findings: Vec::new(),
            metadata_sha256: None,
            media_verified: false,
            license_playback_verified: false,
        }
    }

    #[test]
    fn infers_drm_systems_from_declaration_and_initialization() {
        let mut report = report(InputFormat::Dash, Protection::Cenc);
        report.tracks[0].declaration.system_ids = vec![WIDEVINE_ID.into()];
        report.tracks[0].initialization.as_mut().unwrap().system_ids = vec![PLAYREADY_ID.into()];
        let guidance = configuration_guidance(&report, None);
        assert_eq!(guidance.status, GuidanceStatus::Available);
        assert_eq!(
            guidance.profile,
            Some(GuidanceProfile {
                format: GuidanceFormat::Dash,
                encryption: TargetProtection::Cenc,
            })
        );
        assert_eq!(
            guidance.systems,
            [GuidanceSystem::Widevine, GuidanceSystem::Playready]
        );
        assert_eq!(
            guidance.required_fields,
            [
                GuidanceField::Kid,
                GuidanceField::Key,
                GuidanceField::SignalingSystem,
                GuidanceField::WidevinePssh,
                GuidanceField::PlayreadyLicenseUrl,
            ]
        );
    }

    #[test]
    fn fairplay_guidance_requires_fragmented_mp4_hls_with_cbcs() {
        let selected = Some(GuidanceSystem::Fairplay);
        let guidance =
            configuration_guidance(&report(InputFormat::Hls, Protection::Cbcs), selected);
        assert_eq!(guidance.status, GuidanceStatus::Available);
        assert_eq!(
            guidance.profile,
            Some(GuidanceProfile {
                format: GuidanceFormat::HlsFmp4,
                encryption: TargetProtection::Cbcs,
            })
        );
        assert_eq!(
            guidance.required_fields,
            [
                GuidanceField::Kid,
                GuidanceField::Key,
                GuidanceField::SignalingSystem,
                GuidanceField::Fairplay,
                GuidanceField::HlsKeyUri,
            ]
        );
        for (format, scheme) in [
            (InputFormat::Hls, Protection::Cenc),
            (InputFormat::Dash, Protection::Cbcs),
        ] {
            let guidance = configuration_guidance(&report(format, scheme), selected);
            assert_eq!(guidance.status, GuidanceStatus::UnsupportedProfile);
            assert!(guidance.profile.is_none() && guidance.required_fields.is_empty());
        }
    }

    #[test]
    fn guidance_reports_absent_or_unrecognized_systems() {
        let mut report = report(InputFormat::Dash, Protection::Cenc);
        let absent = configuration_guidance(&report, None);
        assert_eq!(absent.status, GuidanceStatus::DrmUnspecified);
        for unsupported in ["e2719d58-a985-b3c9-781a-b030af78d30e", "widevine"] {
            report.tracks[0].declaration.system_ids = vec![WIDEVINE_ID.into(), unsupported.into()];
            let guidance = configuration_guidance(&report, None);
            assert_eq!(guidance.status, GuidanceStatus::UnsupportedDrm);
            assert!(guidance.profile.is_none() && guidance.required_fields.is_empty());
        }
    }

    #[test]
    fn guidance_requires_matching_and_supported_scheme_evidence() {
        let selected = Some(GuidanceSystem::Widevine);
        for scheme in [Protection::Clear, Protection::Cens, Protection::Cbc1] {
            let guidance = configuration_guidance(&report(InputFormat::Dash, scheme), selected);
            assert_eq!(guidance.status, GuidanceStatus::UnsupportedProfile);
        }
        let mut report = report(InputFormat::Dash, Protection::Cenc);
        report.tracks[0].declaration.scheme = None;
        report.tracks[0].scheme_check = Check::Unchecked;
        assert_eq!(
            configuration_guidance(&report, selected).status,
            GuidanceStatus::SchemeUnresolved
        );
        report.tracks[0].key_id_check = Check::Mismatch;
        assert_eq!(
            configuration_guidance(&report, selected).status,
            GuidanceStatus::EvidenceMismatch
        );
    }

    #[test]
    fn serialized_guidance_uses_cli_literals_and_field_paths() {
        let mut report = report(InputFormat::Hls, Protection::Cbcs);
        report.tracks[0].declaration.system_ids =
            vec![FAIRPLAY_ID.into(), PLAYREADY_ID.into(), WIDEVINE_ID.into()];
        let guidance = configuration_guidance(&report, None);
        let json = serde_json::to_value(&guidance).unwrap();
        assert_eq!(json["status"], guidance.status.as_str());
        assert_eq!(json["profile"]["format"], "hls-fmp4");
        assert_eq!(json["profile"]["encryption"], "cbcs");
        for (index, system) in guidance.systems.iter().enumerate() {
            assert_eq!(json["systems"][index], system.as_str());
            assert_eq!(system.as_str().parse::<GuidanceSystem>(), Ok(*system));
        }
        for (index, field) in guidance.required_fields.iter().enumerate() {
            assert_eq!(json["required_fields"][index], field.as_str());
        }
    }
}
