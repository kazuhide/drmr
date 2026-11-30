//! Key-free DRM diagnostics exposed through the common analyze and verify commands.
use crate::{
    analyze_cli::AnalyzeArgs,
    cancellation::Cancellation,
    convert_cli::{self, Progress, VerifyArgs},
    download_cli::Input,
    reporting,
};
use clap::Args;
use drmr_core::{
    conversion::{
        ConversionError, download_policy,
        drm_diagnostics::{
            DiagnosticReport, DiagnosticStatus,
            compare::{self, ComparisonStatus, Expectations},
            guidance::{self, GuidanceSystem},
            playback,
        },
    },
    inspection::drm_data::{self, DrmDataEncoding, DrmDataKind},
};
use std::{
    io::Write as _,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
};

#[derive(Args, Default)]
pub struct AnalyzeDrmArgs {
    /// Inspect one local PSSH box, `PlayReady` PRO, UUID KID or `PlayReady` GUID KID.
    #[arg(long, value_name = "KIND", value_parser = ["pssh", "playready-pro", "kid-uuid", "kid-playready"],
        conflicts_with_all = ["metadata_only", "download_dir", "resume_download", "fetch_policy", "keys_file", "packager_bin", "max_workers", "decode", "measure"],
        help_heading = "Verification")]
    pub drm_data: Option<String>,
    /// Input encoding (binary by default, text for kid-uuid).
    #[arg(long, value_name = "ENCODING", value_parser = ["binary", "hex", "base64", "text"],
        requires = "drm_data", help_heading = "Verification")]
    drm_encoding: Option<String>,
}

#[derive(Args, Default)]
pub struct VerifyDrmArgs {
    /// Check DRM declarations against DASH or fMP4 HLS initialization metadata.
    #[arg(long, conflicts_with_all = ["plan", "source", "keys_file", "outputs", "manifest_only", "decode",
        "external_validator", "manifest_profile", "hls_validator_bin", "dash_validator_bin", "packager_bin",
        "max_workers", "measure"], help_heading = "Verification")]
    pub drm_only: bool,
    /// Fetch policy for URL input. Applies to manifest and initialization requests.
    #[arg(
        long = "fetch-config",
        requires = "drm_only",
        value_name = "FILE",
        help_heading = "Input"
    )]
    fetch_config: Option<PathBuf>,
    /// Compare schemes, default KIDs and DRM system identifiers with a previous DRM report.
    #[arg(
        long,
        requires = "drm_only",
        value_name = "REPORT",
        help_heading = "Verification"
    )]
    pub baseline: Option<PathBuf>,
    /// Explicit DRM configuration expectations, including intentional changes.
    #[arg(
        long,
        requires = "drm_only",
        value_name = "FILE",
        help_heading = "Verification"
    )]
    pub expect: Option<PathBuf>,
    /// List settings required for an inferred or explicitly selected DRM system.
    #[arg(long, requires = "drm_only", value_name = "SYSTEM", num_args = 0..=1,
        default_missing_value = "auto", require_equals = true,
        value_parser = ["auto", "widevine", "playready", "fairplay"], help_heading = "Reporting")]
    pub suggest_config: Option<String>,
    /// Attach an operator's playback observation for the inspected metadata digest.
    #[arg(
        long,
        requires = "drm_only",
        value_name = "FILE",
        help_heading = "Reporting"
    )]
    pub playback_receipt: Option<PathBuf>,
}

pub fn protect_report(path: &Path, args: &VerifyDrmArgs) -> Result<(), ConversionError> {
    if let Input::Local(path) = Input::parse(path.as_os_str())? {
        let path = path
            .canonicalize()
            .map_err(|_| ConversionError("diagnostic-resource-unavailable"))?;
        reporting::protect(path.parent().unwrap_or(&path), true)?;
    }
    for path in [
        &args.fetch_config,
        &args.baseline,
        &args.expect,
        &args.playback_receipt,
    ]
    .into_iter()
    .flatten()
    {
        reporting::protect(path, false)?;
    }
    Ok(())
}

pub fn analyze(args: &AnalyzeArgs, kind: &str) -> ExitCode {
    let progress = Progress::new(!args.json);
    progress.mark("configuration");
    let kind: DrmDataKind = kind.parse().expect("clap validates DRM data kind");
    let encoding: DrmDataEncoding = args
        .drm
        .drm_encoding
        .as_deref()
        .unwrap_or(if kind == DrmDataKind::KidUuid {
            "text"
        } else {
            "binary"
        })
        .parse()
        .expect("clap validates DRM data encoding");
    let result = (|| {
        let Input::Local(path) = Input::parse(args.input.as_os_str())? else {
            return Err(ConversionError("drm-data-requires-local-file"));
        };
        progress.mark("inspection");
        let bytes = read_bounded(
            &path,
            drm_data::MAX_DRM_DATA_INPUT_BYTES as u64,
            "drm-data-input-unavailable",
        )?;
        drm_data::inspect(kind, encoding, &bytes).map_err(|error| ConversionError(error.0))
    })();
    let result = match result {
        Ok(result) => result,
        Err(error) => return convert_cli::error("analyze", error, args.json, &progress, Some(2)),
    };
    let value = serde_json::to_value(&result).expect("DRM metadata serializes");
    publish("analyze", &progress, args.json, &value, None, || {
        let mut out = std::io::stdout().lock();
        writeln!(out, "DRM data: {}", result.format.as_str())?;
        if let Some(system) = &result.system_id {
            writeln!(out, "SystemID: {system}")?;
        }
        if let Some(version) = result.pssh_version {
            writeln!(out, "PSSH version: {version}")?;
        }
        if let Some(version) = result.playready_header_version {
            writeln!(out, "PlayReady header: {}", version.as_str())?;
        }
        if result.key_ids.is_empty() {
            writeln!(out, "KID: not observed")?;
        }
        for kid in &result.key_ids {
            writeln!(out, "KID: {kid}")?;
        }
        Ok(())
    })
}

fn read_bounded(path: &Path, bound: u64, code: &'static str) -> Result<Vec<u8>, ConversionError> {
    drmr_core::native::read_regular_bounded(path, bound).map_err(|_| ConversionError(code))
}

fn read_comparison_input<T>(
    path: Option<&Path>,
    code: &'static str,
    decode: impl Fn(&[u8]) -> serde_json::Result<T>,
) -> Result<Option<T>, ConversionError> {
    path.map(|path| {
        let bytes = read_bounded(path, 2 * 1024 * 1024, code)?;
        decode(&bytes).map_err(|_| ConversionError(code))
    })
    .transpose()
}

pub fn verify(args: &VerifyArgs) -> ExitCode {
    let progress = Arc::new(Progress::new(!args.json));
    progress.mark("configuration");
    let configuration =
        |error: ConversionError| convert_cli::error("verify", error, args.json, &progress, Some(2));
    let baseline = match read_comparison_input(
        args.drm.baseline.as_deref(),
        "drm-baseline-invalid",
        |bytes| serde_json::from_slice::<DiagnosticReport>(bytes),
    ) {
        Ok(baseline) => baseline,
        Err(error) => return configuration(error),
    };
    let expectations = match read_comparison_input(
        args.drm.expect.as_deref(),
        "drm-expectations-invalid",
        |bytes| serde_json::from_slice::<Expectations>(bytes),
    ) {
        Ok(expectations) => expectations,
        Err(error) => return configuration(error),
    };
    let playback_bytes = args
        .drm
        .playback_receipt
        .as_deref()
        .map(|path| {
            read_bounded(
                path,
                playback::MAX_PLAYBACK_RECEIPT_BYTES as u64,
                "playback-receipt-unavailable",
            )
        })
        .transpose();
    let playback_bytes = match playback_bytes {
        Ok(bytes) => bytes,
        Err(error) => return configuration(error),
    };
    let result = verify_input(args, &progress);
    let result = match result {
        Ok(result) => result,
        Err(error) => return convert_cli::error("verify", error, args.json, &progress, None),
    };
    let comparison = match baseline
        .as_ref()
        .map(|prior| compare::compare(&result, prior))
        .transpose()
    {
        Ok(comparison) => comparison,
        Err(error) => return configuration(error),
    };
    let expectation = match expectations
        .as_ref()
        .map(|expect| compare::check_expectations(&result, expect))
        .transpose()
    {
        Ok(expectation) => expectation,
        Err(error) => return configuration(error),
    };
    let failed = check_failure(result.status, comparison.as_ref(), expectation.as_ref());
    let observation = playback_bytes
        .as_deref()
        .map(|bytes| playback::validate(bytes, result.metadata_sha256.as_deref()))
        .transpose();
    let observation = match observation {
        Ok(observation) => observation,
        Err(error) => return configuration(error),
    };
    let guidance = args.drm.suggest_config.as_deref().map(|name| {
        let requested = (name != "auto").then(|| {
            name.parse::<GuidanceSystem>()
                .expect("clap validates DRM system")
        });
        guidance::configuration_guidance(&result, requested)
    });
    let mut value = serde_json::to_value(&result).expect("DRM diagnosis serializes");
    if let Some(comparison) = &comparison {
        value["comparison"] = serde_json::to_value(comparison).expect("DRM comparison serializes");
    }
    if let Some(expectation) = &expectation {
        value["expectation"] =
            serde_json::to_value(expectation).expect("DRM expectation serializes");
    }
    if let Some(guidance) = &guidance {
        value["configuration_guidance"] =
            serde_json::to_value(guidance).expect("DRM guidance serializes");
    }
    if let Some(observation) = &observation {
        value["operator_playback"] =
            serde_json::to_value(observation).expect("playback receipt serializes");
    }
    publish("verify", &progress, args.json, &value, failed, || {
        write_verification(
            &result,
            comparison.as_ref(),
            expectation.as_ref(),
            guidance.as_ref(),
            observation.as_ref(),
        )
    })
}

fn check_failure(
    status: DiagnosticStatus,
    comparison: Option<&compare::ComparisonReport>,
    expectation: Option<&compare::ComparisonReport>,
) -> Option<&'static str> {
    if let Some(expectation) = expectation {
        if expectation.status != ComparisonStatus::Match {
            Some("drm-expectations-failed")
        } else if comparison.is_some_and(|comparison| {
            comparison
                .differences
                .iter()
                .any(|change| !change.field.is_signaling())
        }) {
            Some("drm-baseline-structure-or-evidence-changed")
        } else {
            None
        }
    } else if let Some(comparison) = comparison {
        (comparison.status != ComparisonStatus::Match).then_some("drm-baseline-comparison-failed")
    } else {
        match status {
            DiagnosticStatus::Consistent => None,
            DiagnosticStatus::Mismatch => Some("drm-initialization-mismatch"),
            DiagnosticStatus::Incomplete => Some("drm-initialization-incomplete"),
        }
    }
}

fn write_verification(
    result: &DiagnosticReport,
    comparison: Option<&compare::ComparisonReport>,
    expectation: Option<&compare::ComparisonReport>,
    guidance: Option<&guidance::ConfigurationGuidance>,
    observation: Option<&playback::OperatorPlaybackReceipt>,
) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    writeln!(
        out,
        "{} DRM initialization: {}",
        result.format.as_str(),
        result.status.as_str()
    )?;
    for track in &result.tracks {
        writeln!(
            out,
            "  {} (line {}, {}): scheme {}, KID {}",
            track.id,
            track.line,
            track.kind.as_str(),
            track.scheme_check.as_str(),
            track.key_id_check.as_str()
        )?;
        for (label, signaling) in std::iter::once(("manifest", &track.declaration)).chain(
            track
                .initialization
                .as_ref()
                .map(|value| ("initialization", value)),
        ) {
            writeln!(
                out,
                "    {label}: scheme {}, KIDs [{}], SystemIDs [{}]",
                signaling.scheme.map_or("unknown", |scheme| scheme.as_str()),
                signaling.key_ids.join(", "),
                signaling.system_ids.join(", ")
            )?;
        }
        for code in &track.findings {
            writeln!(out, "    {code}")?;
        }
    }
    for code in &result.findings {
        writeln!(out, "  {code}")?;
    }
    if let Some(digest) = &result.metadata_sha256 {
        writeln!(out, "Metadata SHA-256: {digest}")?;
    }
    for (label, check) in [
        ("Baseline comparison", comparison),
        ("Expectation", expectation),
    ] {
        if let Some(check) = check {
            writeln!(out, "{label}: {}", check.status.as_str())?;
            for change in &check.differences {
                writeln!(
                    out,
                    "  {}: {}",
                    change.track_id.as_deref().unwrap_or("presentation"),
                    change.field.as_str()
                )?;
            }
        }
    }
    if let Some(guidance) = guidance {
        writeln!(out, "Configuration guidance: {}", guidance.status.as_str())?;
        if let Some(profile) = guidance.profile {
            writeln!(
                out,
                "  Output: {} / {}",
                profile.format.as_str(),
                profile.encryption.as_str()
            )?;
            for field in &guidance.required_fields {
                writeln!(out, "  {}: {}", field.as_str(), field.description())?;
            }
        }
    }
    if let Some(observation) = observation {
        writeln!(
            out,
            "Operator playback: {} ({})",
            observation.outcome.as_str(),
            observation.key_system.as_str()
        )?;
    }
    writeln!(
        out,
        "Media verification: not run. License verification by drmr: not run."
    )
}

fn verify_input(
    args: &VerifyArgs,
    progress: &Arc<Progress>,
) -> Result<DiagnosticReport, ConversionError> {
    let path = args
        .output
        .as_ref()
        .ok_or(ConversionError("drm-diagnostics-manifest-required"))?;
    let input = Input::parse(path.as_os_str())?;
    let cancellation =
        Cancellation::install().map_err(|_| ConversionError("signal-monitor-unavailable"))?;
    let converter = convert_cli::converter(
        "packager",
        None,
        false,
        progress.clone(),
        cancellation.stop.clone(),
    );
    match input {
        Input::Local(path) => {
            if args.drm.fetch_config.is_some() {
                return Err(ConversionError("download-options-require-url"));
            }
            progress.mark("inspection");
            converter.verify_drm(&path)
        }
        Input::Url(url) => {
            let policy = download_policy::read(&url, args.drm.fetch_config.as_deref())?;
            progress.mark("acquisition");
            converter.verify_drm_url(&url, &policy)
        }
    }
}

fn publish(
    command: &str,
    progress: &Progress,
    as_json: bool,
    value: &serde_json::Value,
    failed: Option<&'static str>,
    human: impl FnOnce() -> std::io::Result<()>,
) -> ExitCode {
    progress.mark("publication");
    if progress
        .write_result(|| reporting::render(value, as_json, human))
        .is_err()
    {
        progress.diagnostic(command, "result-output-unavailable");
        return ExitCode::from(1);
    }
    if let Some(code) = failed {
        progress.diagnostic(command, code);
        ExitCode::from(1)
    } else {
        progress.finish();
        ExitCode::SUCCESS
    }
}
