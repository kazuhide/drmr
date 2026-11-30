//! Generic media commands with protected operator key files and secret-free summaries.

pub(crate) use crate::progress::Progress;
use clap::Args;
use drmr_core::conversion::{
    ConversionError, ConversionReport, ConversionRequest, Converter, ProcessingMode,
    VerificationReport, VerificationRequest, VerificationSource,
    dash_addressing::DashAddressing,
    key_file::{self, OperatorKeys},
    measurement::MeasurementReport,
};
use drmr_core::inspection::{self, OutputFormat, TargetProtection};
use drmr_core::toolrun::{Secrets, ToolRunner};
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

/// Additional media validation is independent of metadata and result-format flags.
#[derive(Clone, Args)]
pub struct DecodeOptions {
    /// Add complete decoding to the required native media checks.
    #[arg(long)]
    #[arg(help_heading = "Verification")]
    pub decode: bool,
}

pub(crate) const fn decode_summary(
    evidence: drmr_core::conversion::DecodeEvidence,
) -> &'static str {
    use drmr_core::conversion::DecodeEvidence;
    match evidence {
        DecodeEvidence::NotChecked { .. } => "Additional complete decoding: not requested.",
        DecodeEvidence::SourceDecoded => "Complete source decoding: passed.",
        DecodeEvidence::ContentCompared { equal: true } => {
            "Complete decoded-content comparison: passed."
        }
        DecodeEvidence::ContentCompared { equal: false } => {
            "Complete decoded-content comparison: failed."
        }
    }
}

#[derive(Clone, Args)]
pub struct ConvertArgs {
    /// Local source media or a supported HLS, static DASH, or MP4 URL. The source is never overwritten.
    #[arg(required_unless_present = "plan", conflicts_with = "plan")]
    #[arg(help_heading = "Input", value_name = "INPUT")]
    pub input: Option<PathBuf>,
    /// Execute the exact source and media intent in a saved plan; keys stay separate.
    #[arg(long = "plan-file", conflicts_with_all = ["input", "download_dir", "resume_download", "fetch_policy", "to", "format", "output_file", "output_dir", "outputs", "manifest_profile", "external_manifest_check"])]
    #[arg(help_heading = "Plan", value_name = "FILE")]
    pub plan: Option<PathBuf>,
    #[command(flatten)]
    pub acquisition: crate::download_cli::DownloadOptions,
    /// Target protection: clear, cenc, cbcs, hls-aes128, or hls-sample-aes.
    #[arg(long = "encryption", required_unless_present_any = ["plan", "outputs"], conflicts_with = "outputs")]
    #[arg(help_heading = "Output", value_name = "MODE")]
    pub to: Option<TargetProtection>,
    /// Output profile: mp4, dash, hls-fmp4, or hls-ts.
    #[arg(long = "output-format", value_parser = crate::output_cli::parse_format)]
    #[arg(help_heading = "Output", value_name = "FORMAT")]
    pub format: Option<OutputFormat>,
    /// Processing mode: segments keeps source boundaries; stitch joins media before packaging.
    /// HLS/DASH output from stitch is segmented again. Default: auto.
    #[arg(long, value_enum, conflicts_with = "plan")]
    #[arg(help_heading = "Output", value_name = "MODE")]
    pub processing: Option<ProcessingMode>,
    /// DASH segment references for new output; default: template. Source directories are retained.
    #[arg(long, value_enum, conflicts_with = "plan")]
    #[arg(help_heading = "Output", value_name = "MODE")]
    pub dash_addressing: Option<DashAddressing>,
    /// JSON output list; publish all verified results together in one new directory.
    #[arg(long = "output-config", conflicts_with_all = ["plan", "to", "format", "output_file"])]
    #[arg(help_heading = "Output", value_name = "FILE")]
    pub outputs: Option<PathBuf>,
    /// A new single MP4 file; existing destinations are refused.
    #[arg(long, conflicts_with_all = ["plan", "output_dir", "outputs"])]
    #[arg(help_heading = "Output", value_name = "FILE")]
    pub output_file: Option<PathBuf>,
    /// A new streaming result or named-output directory; overrides `output_dir` in the output config.
    #[arg(long, conflicts_with_all = ["plan", "output_file"])]
    #[arg(help_heading = "Output", value_name = "DIR")]
    pub output_dir: Option<PathBuf>,
    /// Final native manifest rules; apple-vod applies only to HLS outputs.
    #[arg(long, value_enum, conflicts_with = "plan")]
    #[arg(help_heading = "Verification", value_name = "PROFILE")]
    pub manifest_profile: Option<drmr_core::conversion::manifest_lint::ManifestProfile>,
    /// Require an external final-manifest check in addition to native checks.
    #[arg(long, conflicts_with = "plan")]
    #[arg(help_heading = "Verification")]
    pub external_manifest_check: bool,
    /// Protected JSON configuration with distinct input and output keys.
    #[arg(long)]
    #[arg(help_heading = "Input", value_name = "FILE")]
    pub keys_file: Option<PathBuf>,
    /// Shaka Packager executable, selected by the operator.
    #[arg(long, default_value = "packager")]
    #[arg(help_heading = "Tools", value_name = "PROGRAM")]
    pub packager_bin: String,
    /// Upper bound for simultaneous media work (1-64); default adapts to CPU and memory.
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=64))]
    #[arg(help_heading = "Execution", value_name = "N")]
    pub max_workers: Option<u8>,
    #[command(flatten)]
    pub decoding: DecodeOptions,
    /// Apple mediastreamvalidator executable for requested final HLS manifest checks.
    #[arg(long, default_value = "mediastreamvalidator")]
    #[arg(help_heading = "Tools", value_name = "PROGRAM")]
    pub hls_validator_bin: String,
    /// PHP executable for requested local DASH-IF manifest checks.
    #[arg(long = "php-bin", default_value = "php")]
    #[arg(help_heading = "Tools", value_name = "PROGRAM")]
    pub dash_validator_bin: String,
    /// Print the versioned result as one JSON object.
    #[arg(long)]
    #[arg(help_heading = "Reporting")]
    pub json: bool,
    /// Include detailed observed statistics in the result; does not change verification.
    #[arg(long = "stats")]
    #[arg(help_heading = "Reporting")]
    pub measure: bool,
    /// Write the same structured result to a new private JSON file.
    #[arg(long)]
    #[arg(help_heading = "Reporting", value_name = "FILE")]
    pub report_file: Option<PathBuf>,
}

impl ConvertArgs {
    pub(crate) fn destination(&self) -> Option<&std::path::Path> {
        self.output_file.as_deref().or(self.output_dir.as_deref())
    }
}

#[derive(Args)]
pub struct VerifyArgs {
    /// Result media, or a local or HTTP(S) DASH/HLS manifest with --drm-only.
    #[arg(required_unless_present = "plan", conflicts_with = "plan")]
    pub output: Option<PathBuf>,
    /// Verify saved-plan source fingerprints, output intent, and complete media correspondence.
    #[arg(long = "plan-file", conflicts_with_all = ["output", "source", "outputs"])]
    #[arg(help_heading = "Plan", value_name = "FILE")]
    pub plan: Option<PathBuf>,
    /// Expected named-output configuration for independently checking an existing result root.
    #[arg(long = "output-config", conflicts_with_all = ["plan", "manifest_only"])]
    #[arg(help_heading = "Output", value_name = "FILE")]
    pub outputs: Option<PathBuf>,
    #[command(flatten)]
    pub manifest: ManifestArgs,
    #[command(flatten)]
    pub drm: crate::drm_cli::VerifyDrmArgs,
    /// Original source media. Required to verify content correspondence.
    #[arg(long, required_unless_present_any = ["plan", "manifest_only", "drm_only"])]
    #[arg(help_heading = "Input", value_name = "INPUT")]
    pub source: Option<PathBuf>,
    /// Protected JSON configuration: input keys for source, output keys for result.
    #[arg(long)]
    #[arg(help_heading = "Input", value_name = "FILE")]
    pub keys_file: Option<PathBuf>,
    /// Shaka Packager executable, selected by the operator.
    #[arg(long, default_value = "packager")]
    #[arg(help_heading = "Tools", value_name = "PROGRAM")]
    pub packager_bin: String,
    /// Upper bound for simultaneous media or native manifest work (1-64); default adapts to CPU and memory.
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=64))]
    #[arg(help_heading = "Execution", value_name = "N")]
    pub max_workers: Option<u8>,
    /// Add complete source and result decoding to the required native media checks.
    #[arg(long, conflicts_with = "manifest_only")]
    #[arg(help_heading = "Verification")]
    pub decode: bool,
    /// Print the versioned verification result as one JSON object.
    #[arg(long)]
    #[arg(help_heading = "Reporting")]
    pub json: bool,
    /// Include detailed observed statistics in the result; does not change verification.
    #[arg(long = "stats")]
    #[arg(help_heading = "Reporting")]
    pub measure: bool,
    /// Write the same structured result to a new private JSON file.
    #[arg(long)]
    #[arg(help_heading = "Reporting", value_name = "FILE")]
    pub report_file: Option<PathBuf>,
}

#[derive(Args)]
pub struct ManifestArgs {
    /// Check final HLS/DASH manifests with native rules, without reading media or keys.
    #[arg(long, conflicts_with_all = ["plan", "source", "keys_file"])]
    #[arg(help_heading = "Verification")]
    pub manifest_only: bool,
    /// Require an external final-manifest check in addition to the native checks.
    #[arg(long = "external-manifest-check", conflicts_with = "plan")]
    #[arg(help_heading = "Verification")]
    pub external_validator: bool,
    /// Final native manifest profile (default: base); apple-vod adds HLS authoring-guide rules.
    #[arg(long, value_enum, conflicts_with = "plan")]
    #[arg(help_heading = "Verification", value_name = "PROFILE")]
    pub manifest_profile: Option<drmr_core::conversion::manifest_lint::ManifestProfile>,
    /// External HLS executable; defaults to mediastreamvalidator when requested.
    #[arg(long)]
    #[arg(help_heading = "Tools", value_name = "PROGRAM")]
    pub hls_validator_bin: Option<String>,
    /// External DASH PHP executable; defaults to php when requested.
    #[arg(long = "php-bin")]
    #[arg(help_heading = "Tools", value_name = "PROGRAM")]
    pub dash_validator_bin: Option<String>,
}

pub(crate) fn load(path: Option<&PathBuf>) -> Result<OperatorKeys, ConfigurationError> {
    path.map_or_else(
        || Ok(OperatorKeys::default()),
        |path| key_file::read_single_named_diagnostic(path, "default").map_err(Into::into),
    )
}

pub(crate) fn load_source(path: Option<&PathBuf>) -> Result<OperatorKeys, ConfigurationError> {
    path.map_or_else(
        || Ok(OperatorKeys::default()),
        |path| key_file::read_canonical_source_diagnostic(path).map_err(Into::into),
    )
}

pub(crate) fn converter(
    packager: &str,
    maximum: Option<u8>,
    decode: bool,
    progress: Arc<Progress>,
    stop: drmr_core::concurrency::Stop,
) -> Converter {
    let runner = Arc::new(ToolRunner::new(Arc::new(Secrets::new()), progress.clone()));
    Converter::new(runner, packager, "ffmpeg")
        .with_decode(decode)
        .with_activity_sink(progress)
        .with_stop(stop)
        .with_max_workers(maximum.map(usize::from))
        .expect("clap validates the worker upper bound")
}

fn manifest_error_hint(code: &str) -> Option<&'static str> {
    match code {
        "dash-nominal-duration-not-representable" => Some(
            "The retained segment boundaries cannot use duration-based DASH addressing. Create a new plan using --dash-addressing template-timeline.",
        ),
        "external-validator-required" => Some(
            "Use --external-manifest-check with --manifest-only to request an external engine; executable paths only configure that request.",
        ),
        "manifest-lint-profile-unsupported" => Some(
            "Use --manifest-profile base for DASH. The apple-vod profile applies only to HLS outputs and manifests.",
        ),
        "native-manifest-lint-failed" => Some(
            "Review native_manifest diagnostics and incomplete coverage. Native checks establish only their named manifest scope; media and external checks remain separate.",
        ),
        _ => None,
    }
}

fn processing_error_hint(code: &str) -> Option<&'static str> {
    match code {
        "processing-segments-source-required" => Some(
            "Segments mode requires a supported segmented HLS or DASH input. Use --processing auto or stitch for a single MP4 input.",
        ),
        "processing-container-change-not-supported" => Some(
            "Use --processing auto or stitch for this container change. Segments mode requires a supported matching input and output container.",
        ),
        "processing-profile-not-supported" => Some(
            "The requested mode does not support this input/output profile. Review docs/media-processing.md and select an available route.",
        ),
        "processing-plan-override-not-supported" => Some(
            "Execute the saved plan without --processing, or save a new plan with the intended mode.",
        ),
        _ => None,
    }
}

fn download_error_hint(code: &str) -> Option<&'static str> {
    match code {
        "download-directory-required" => Some(
            "URL input requires --download-dir pointing to a new directory under an existing parent.",
        ),
        "download-options-require-url" => {
            Some("Use --download-dir, --resume-download, and --fetch-config only with URL input.")
        }
        "download-output-overlap" => {
            Some("Choose separate download and output paths; neither may contain the other.")
        }
        "download-directory-exists" => Some(
            "Choose a new --download-dir, or convert the retained local entrypoint as local input.",
        ),
        "download-destination-unsafe" => Some(
            "Choose new download and output paths whose immediate parent directories already exist.",
        ),
        "fetch-policy-invalid" => {
            Some("Use an owner-only JSON object with supported, correctly typed fetch settings.")
        }
        "download-source-unavailable" => Some(
            "Check network access, allowed origins, authentication, and fetch limits in --fetch-config.",
        ),
        "download-source-not-supported" => Some(
            "URL input requires supported completed HLS, single-Period static DASH using SegmentTemplate with a finite SegmentTimeline, or self-contained MP4. Supply input keys separately; key and license URIs are never fetched. See docs/conversion-support.md.",
        ),
        "download-source-changed" => Some(
            "The retained source changed or became unavailable. Inspect it and choose a new download directory before retrying the URL.",
        ),
        "download-graph-limit" => Some(
            "The source references exceed the bounded URL acquisition profile. See docs/media-processing.md.",
        ),
        "download-cleanup-unconfirmed" => Some(
            "Partial source cleanup could not be confirmed. Inspect the chosen download directory before retrying.",
        ),
        "download-resume-cache-unsafe" => Some(
            "The completed-resource cache does not match this source and destination, or its ownership is unsafe. Use a new download directory; existing cache entries are never adopted or repaired.",
        ),
        "download-resume-in-use" => Some(
            "Another process is using the completed-resource cache. Wait for that acquisition to finish before retrying the same download directory.",
        ),
        "download-resume-cleanup-unconfirmed" => Some(
            "Cache cleanup could not be confirmed. Inspect the hidden sibling cache beside the requested download directory; changed or unknown files are preserved.",
        ),
        _ => None,
    }
}

fn error_hint(code: &str) -> Option<&'static str> {
    match code {
        "key-file-invalid" => Some(
            "Use an owner-only schema-version-2 JSON key file with input keys and named output keys; the simple output ID is default.",
        ),
        "cancelled" => Some(
            "Check the destination and job status before retrying; cancellation is not a media verification result.",
        ),
        "verification-mismatch" => {
            Some("Review every source/result check. Do not use the result as verified media.")
        }
        "media-tool-unavailable-or-timeout" | "media-tool-timeout" => Some(
            "Check external tool discovery and source compatibility, and review the configured media timeout.",
        ),
        "media-cleanup-unconfirmed" => Some(
            "Cleanup is unconfirmed. Resolve the owned process failure before retrying; no verified result is established.",
        ),
        "output-signaling-profile-not-supported" => Some(
            "Use the documented input, output and DRM-signaling combination. Unsupported existing or unknown metadata is refused. See docs/conversion-support.md.",
        ),
        "resource-budget" => Some(
            "Free memory or run fewer jobs; the worker maximum does not override memory admission.",
        ),
        "media-output-limit" => {
            Some("The tool output exceeded the capture limit. Partial evidence is never accepted.")
        }
        "input-key-required" => Some(
            "Provide every source key in input.keys; use input.hls_keys for HLS AES-128 or SAMPLE-AES.",
        ),
        "output-key-required" => Some(
            "Provide kid and key in the selected outputs entry of --keys-file; simple conversion selects outputs.default.",
        ),
        "output-key-role-mismatch" => Some(
            "For cenc/cbcs, provide kid and key in the selected named output. HLS AES-128 and SAMPLE-AES use key and hls_key_uri without a KID; SAMPLE-AES also needs iv. Omit key entries for clear outputs.",
        ),
        "hls-key-uri-required" => {
            Some("Provide output.hls_key_uri for CBCS HLS playlist signaling.")
        }
        "output-key-not-used" => {
            Some("For clear output, omit the output section from --keys-file.")
        }
        "target-requires-hls-output" => {
            Some("Use --output-format hls-fmp4 or --output-format hls-ts for HLS AES-128.")
        }
        "single-track-mp4-required" | "mp4-output-requires-one-track" => {
            Some("Use DASH or HLS output for separate video and audio tracks.")
        }
        "finite-audio-tail-not-supported" => Some(
            "This source has a finite audio trim that the backend cannot preserve. See docs/media-processing.md.",
        ),
        "output-exists-or-unsafe" | "output-exists-or-publish-failed" => {
            Some("Choose a new output path under an existing directory.")
        }
        "temporary-workspace-parent-unsafe" => Some(
            "Choose an output or temporary parent directory owned by your user that other users cannot modify. See docs/security.md.",
        ),
        "packet-timing-unavailable" => Some(
            "Use an FFmpeg build that supplies complete packet timestamps and durations. See docs/media-processing.md.",
        ),
        _ => download_error_hint(code)
            .or_else(|| processing_error_hint(code))
            .or_else(|| manifest_error_hint(code))
            .or_else(|| crate::output_cli::error_hint(code))
            .or_else(|| crate::reporting::error_hint(code))
            .or_else(|| crate::bundle_cli::error_hint(code))
            .or_else(|| crate::plan_cli::error_hint(code)),
    }
}

pub(crate) fn error_value(
    command: &str,
    error: impl Into<ConfigurationError>,
    progress: &Progress,
) -> serde_json::Value {
    configured_error_value(command, &error.into(), progress)
}
fn configured_error_value(
    command: &str,
    error: &ConfigurationError,
    progress: &Progress,
) -> serde_json::Value {
    let mut value = serde_json::json!({
        "schema_version": 1, "command": command,
        "status": if error.cause.0 == "cancelled" { "cancelled" } else { "failed" },
        "error": {"code": error.cause.0, "hint": error.hint().unwrap_or_else(|| "Review the error code and source profile before retrying with a new output destination.".into()), "last_activity": progress.last_activity()}
    });
    if let Some(diagnostic) = &error.diagnostic {
        value["error"]["configuration"] =
            serde_json::to_value(diagnostic).expect("safe configuration fields serialize");
    }
    value
}
pub(crate) fn error(
    command: &str,
    error: impl Into<ConfigurationError>,
    as_json: bool,
    progress: &Progress,
    exit_override: Option<u8>,
) -> ExitCode {
    let error = error.into();
    let code = error.cause.0;
    progress.diagnostic(command, code);
    let value = configured_error_value(command, &error, progress);
    let result = progress.write_result(|| {
        crate::reporting::render(&value, as_json, || {
            if !progress.structured()
                && let Some(hint) = error.hint()
            {
                writeln!(std::io::stderr().lock(), "{hint}")
            } else {
                Ok(())
            }
        })
    });
    if result.is_err() {
        progress.diagnostic(command, "result-output-unavailable");
        return ExitCode::from(1);
    }
    if code == "cancelled" {
        return ExitCode::from(130);
    }
    ExitCode::from(exit_override.or(error.exit).unwrap_or({
        if matches!(
            code,
            "key-file-invalid"
                | "output-destination-required"
                | "output-destination-conflict"
                | "mp4-output-file-required"
                | "stream-output-dir-required"
                | "report-destination-overlap"
                | "report-destination-exists"
                | "report-destination-unsafe"
                | "external-validator-required"
                | "manifest-lint-profile-unsupported"
                | "execution-plan-invalid"
                | "execution-plan-exists"
                | "execution-plan-destination-unsafe"
                | "temporary-workspace-parent-unsafe"
                | "plan-requires-single-output"
                | "download-directory-required"
                | "download-options-require-url"
                | "download-output-overlap"
                | "download-directory-exists"
                | "download-destination-unsafe"
                | "download-url-invalid"
                | "download-url-scheme-not-supported"
                | "fetch-policy-invalid"
                | "input-key-required"
                | "output-key-required"
                | "output-key-not-used"
                | "output-key-role-mismatch"
                | "hls-sample-output-iv-required"
                | "output-iv-not-used"
                | "hls-key-uri-required"
                | "multi-track-mp4-output-not-supported"
                | "target-requires-hls-output"
                | "input-format-not-supported"
                | "single-track-mp4-required"
                | "input-protection-not-supported"
                | "output-signaling-profile-not-supported"
                | "output-spec-invalid"
                | "execution-plan-output-keys-mismatch"
                | "execution-plan-drm-mismatch"
        ) {
            2
        } else {
            1
        }
    }))
}
pub(crate) struct ConfigurationError {
    pub(crate) cause: ConversionError,
    pub(crate) exit: Option<u8>,
    diagnostic: Option<drmr_core::conversion::configuration::Diagnostic>,
}
impl From<ConversionError> for ConfigurationError {
    fn from(cause: ConversionError) -> Self {
        Self {
            cause,
            exit: None,
            diagnostic: None,
        }
    }
}

impl From<drmr_core::conversion::configuration::Failure> for ConfigurationError {
    fn from(error: drmr_core::conversion::configuration::Failure) -> Self {
        Self {
            cause: error.cause,
            exit: None,
            diagnostic: Some(error.diagnostic),
        }
    }
}
impl ConfigurationError {
    fn hint(&self) -> Option<String> {
        self.diagnostic
            .as_ref()
            .map(drmr_core::conversion::configuration::Diagnostic::message)
            .or_else(|| error_hint(self.cause.0).map(str::to_owned))
    }
}

pub(crate) fn json(value: &serde_json::Value) -> std::io::Result<()> {
    if let Some(result) = crate::common_job::result(value) {
        return result;
    }
    let mut out = std::io::stdout().lock();
    serde_json::to_writer_pretty(&mut out, value)?;
    writeln!(out)
}

pub(crate) fn configured_download(
    args: &ConvertArgs,
    input: &crate::download_cli::Input,
    output: &std::path::Path,
) -> Result<Option<drmr_core::source::FetchPolicy>, ConfigurationError> {
    match input {
        crate::download_cli::Input::Local(_) => {
            if args.acquisition.download_dir.is_some()
                || args.acquisition.fetch_policy.is_some()
                || args.acquisition.resume_download
            {
                Err(ConversionError("download-options-require-url").into())
            } else {
                Ok(None)
            }
        }
        crate::download_cli::Input::Url(url) => {
            let directory = args
                .acquisition
                .download_dir
                .as_ref()
                .ok_or(ConversionError("download-directory-required"))?;
            crate::download_cli::preflight(directory, output).map_err(|cause| {
                ConfigurationError {
                    exit: Some(2),
                    ..cause.into()
                }
            })?;
            drmr_core::conversion::download_policy::read(
                url,
                args.acquisition.fetch_policy.as_deref(),
            )
            .map(Some)
            .map_err(Into::into)
        }
    }
}

struct CompletedConversion {
    report: ConversionReport,
    download: Option<serde_json::Value>,
    format: OutputFormat,
}

impl CompletedConversion {
    fn write(
        self,
        args: &ConvertArgs,
        input: &crate::download_cli::Input,
        measurement: Option<&MeasurementReport>,
        progress: &Progress,
    ) -> std::io::Result<()> {
        let summary = (!args.json).then(|| {
            crate::conversion_summary::Summary::single(
                &self.report,
                crate::conversion_summary::Source::direct(
                    input,
                    args.acquisition.download_dir.as_deref(),
                ),
                args.destination().expect("clap requires the direct output"),
                self.format,
                args.to.expect("clap requires the direct target"),
            )
        });
        let elapsed = progress.elapsed();
        let downloaded = progress.downloaded_resources();
        let mut value = serde_json::to_value(&self.report).expect("conversion report serializes");
        if let Some(download) = self.download {
            value["download"] = download;
        }
        crate::reporting::measurements(&mut value, measurement);
        progress.write_result(|| {
            crate::reporting::render(&value, args.json, || {
                conversion_text(&self.report)?;
                if let Some(summary) = summary {
                    summary.write(&mut std::io::stdout().lock(), elapsed, downloaded)?;
                }
                Ok(())
            })
        })
    }
}

fn execute_conversion(
    command: &Converter,
    args: &ConvertArgs,
    input: &crate::download_cli::Input,
    fetch_policy: Option<&drmr_core::source::FetchPolicy>,
    local_format: Option<OutputFormat>,
    keys: &OperatorKeys,
    progress: &Progress,
) -> Result<CompletedConversion, ConversionError> {
    let downloaded = match input {
        crate::download_cli::Input::Url(url) => {
            progress.mark("acquisition");
            let source = command.download_source(
                url,
                args.acquisition
                    .download_dir
                    .as_deref()
                    .expect("URL download directory was checked"),
                args.destination().expect("clap requires a direct output"),
                fetch_policy.expect("URL fetch policy was checked"),
            )?;
            progress.source_retained();
            Some(source)
        }
        crate::download_cli::Input::Local(_) => None,
    };
    let source = downloaded.as_ref().map_or_else(
        || match input {
            crate::download_cli::Input::Local(path) => path.as_path(),
            crate::download_cli::Input::Url(_) => unreachable!("URL acquisition returned a source"),
        },
        |source| source.entrypoint(),
    );
    let format = if let Some(format) = local_format {
        format
    } else {
        progress.mark("inspection");
        command.default_output_format(source)?
    };
    crate::output_cli::validate(args.dash_addressing, [format])?;
    crate::output_cli::validate_destination(
        args.output_file.as_deref(),
        args.output_dir.as_deref(),
        format,
    )?;
    progress.mark("input-preparation");
    let request = ConversionRequest {
        input: source,
        output: args.destination().expect("clap requires a direct output"),
        format,
        target: args.to.expect("clap requires a direct target"),
        input_keys: &keys.input,
        hls_input_keys: &keys.hls_input,
        output_key: keys.output.as_ref(),
        hls_key_uri: keys.output.as_ref().and_then(|_| keys.hls_output_uri()),
        hls_output_key: keys.hls_output.as_ref(),
    };
    let report = match &downloaded {
        Some(source) => command.convert_downloaded(source, request),
        None => command.convert(request),
    }?;
    let download = downloaded.as_ref().map(|source| {
        serde_json::json!({
            "directory": source.directory().to_string_lossy(),
            "entrypoint": source.entrypoint().to_string_lossy(),
            "entrypoint_relative": source.entrypoint_relative().to_string_lossy(),
            "retained": true
        })
    });
    Ok(CompletedConversion {
        report,
        download,
        format,
    })
}

fn configured_format(
    command: &Converter,
    args: &ConvertArgs,
    input: &crate::download_cli::Input,
    progress: &Progress,
) -> Result<Option<OutputFormat>, ConversionError> {
    match (input, args.format) {
        (_, Some(format)) => Ok(Some(format)),
        (crate::download_cli::Input::Local(path), None) => {
            progress.mark("inspection");
            command.default_output_format(path).map(Some)
        }
        (crate::download_cli::Input::Url(_), None) => Ok(None),
    }
}

fn processing_text(
    out: &mut impl Write,
    processing: &inspection::ActualProcessing,
) -> std::io::Result<()> {
    use drmr_core::conversion::processing::BoundaryHandling;
    if let Some(mode) = processing.mode {
        writeln!(out, "Processing mode: {}", mode.as_str())?;
    }
    if let Some(boundaries) = processing.boundaries {
        let description = match boundaries {
            BoundaryHandling::Preserve => "original segment boundaries preserved",
            BoundaryHandling::Resegment => "output segmented again",
            BoundaryHandling::NotApplicable => "no output segmentation",
        };
        writeln!(out, "Segment boundaries: {description}")?;
    }
    writeln!(out, "Processing route: {}", processing.route.as_str())?;
    writeln!(
        out,
        "Input preparation: {}",
        processing.input_preparation.description()
    )?;
    writeln!(out, "Reason: {}", processing.explanation)?;
    let tools = processing
        .required_tools
        .iter()
        .map(|tool| tool.as_str())
        .collect::<Vec<_>>();
    writeln!(out, "Required tools: {}", tools.join(", "))
}

pub(crate) fn conversion_text(report: &ConversionReport) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    writeln!(
        out,
        "Converted: {} -> {}",
        report.input.protection.as_str(),
        report.output.protection.as_str()
    )
    .and_then(|()| {
        if let Some(processing) = &report.processing {
            processing_text(&mut out, processing)?;
        }
        Ok(())
    })
    .and_then(|()| {
        writeln!(
            out,
            "Verified stream metadata, packet payloads, and packet timing."
        )?;
        writeln!(
            out,
            "{}",
            decode_summary(report.verification.decode_evidence)
        )
    })
}

fn convert_saved(args: &ConvertArgs, path: &std::path::Path) -> ExitCode {
    if args.processing.is_some() || args.dash_addressing.is_some() {
        let progress = Progress::new(!args.json);
        progress.mark("configuration");
        return error(
            "convert",
            ConversionError("processing-plan-override-not-supported"),
            args.json,
            &progress,
            Some(2),
        );
    }
    crate::plan_cli::convert(args, path)
}

fn configured_converter(
    args: &ConvertArgs,
    keys: &OperatorKeys,
    progress: Arc<Progress>,
    stop: drmr_core::concurrency::Stop,
) -> Converter {
    crate::output_cli::validation(
        crate::output_cli::configure(
            converter(
                &args.packager_bin,
                args.max_workers,
                args.decoding.decode,
                progress,
                stop,
            ),
            args.dash_addressing,
        )
        .with_download_resume(args.acquisition.resume_download)
        .with_processing(args.processing.unwrap_or_default())
        .with_output_signaling(keys.signaling.clone()),
        args.manifest_profile,
        args.external_manifest_check,
        crate::output_cli::manifest_tools(&args.hls_validator_bin, &args.dash_validator_bin),
    )
}

pub fn convert(args: &ConvertArgs) -> ExitCode {
    if let Some(path) = &args.plan {
        return convert_saved(args, path);
    }
    if args.outputs.is_some() {
        return crate::bundle_cli::convert_direct(args);
    }
    let progress = Arc::new(Progress::new(!args.json));
    progress.mark("configuration");
    let input = match crate::download_cli::Input::parse(
        args.input
            .as_deref()
            .expect("clap requires a direct input")
            .as_os_str(),
    ) {
        Ok(input) => input,
        Err(cause) => return error("convert", cause, args.json, &progress, None),
    };
    let Some(output) = args.destination() else {
        return error(
            "convert",
            ConversionError("output-destination-required"),
            args.json,
            &progress,
            Some(2),
        );
    };
    let fetch_policy = match configured_download(args, &input, output) {
        Ok(policy) => policy,
        Err(cause) => return error("convert", cause, args.json, &progress, None),
    };
    let Ok(cancellation) = crate::cancellation::Cancellation::install() else {
        return error(
            "convert",
            ConversionError("signal-monitor-unavailable"),
            args.json,
            &progress,
            None,
        );
    };
    let keys = match load(args.keys_file.as_ref()) {
        Ok(keys) => keys,
        Err(cause) => return error("convert", cause, args.json, &progress, None),
    };
    if let Err(cause) =
        keys.validate_output_settings(args.format, args.to.expect("clap requires a direct target"))
    {
        return error("convert", cause, args.json, &progress, Some(2));
    }
    let converter = configured_converter(args, &keys, progress.clone(), cancellation.stop.clone());
    let local_format = match configured_format(&converter, args, &input, &progress) {
        Ok(value) => value,
        Err(cause) => return error("convert", cause, args.json, &progress, None),
    };
    if let Some(format) = local_format
        && let Err(cause) = crate::output_cli::validate_destination(
            args.output_file.as_deref(),
            args.output_dir.as_deref(),
            format,
        )
    {
        return error("convert", cause, args.json, &progress, Some(2));
    }
    let execute = |command: &Converter| {
        execute_conversion(
            command,
            args,
            &input,
            fetch_policy.as_ref(),
            local_format,
            &keys,
            &progress,
        )
    };
    let (result, measurement) = if args.measure {
        let (result, measurement) = converter.measure(execute);
        (result, Some(measurement))
    } else {
        (execute(&converter), None)
    };
    let completed = match result {
        Ok(report) => report,
        Err(cause) => return error("convert", cause, args.json, &progress, None),
    };
    if cancellation.stop.is_set() {
        return error(
            "convert",
            ConversionError("cancelled"),
            args.json,
            &progress,
            None,
        );
    }
    let result = completed.write(args, &input, measurement.as_ref(), &progress);
    if result.is_err() {
        progress.diagnostic("convert", "result-output-unavailable");
    } else {
        progress.finish();
    }
    ExitCode::from(u8::from(result.is_err()))
}

pub fn verify(args: &VerifyArgs) -> ExitCode {
    if args.drm.drm_only {
        return crate::drm_cli::verify(args);
    }
    if args.manifest.manifest_only {
        return crate::bundle_cli::verify_manifest(args);
    }
    if let Some(path) = &args.plan {
        return crate::plan_cli::verify(args, path);
    }
    if args.outputs.is_some() {
        return crate::bundle_cli::verify_direct(args);
    }
    let progress = Arc::new(Progress::new(!args.json));
    progress.mark("configuration");
    let Ok(cancellation) = crate::cancellation::Cancellation::install() else {
        return error(
            "verify",
            ConversionError("signal-monitor-unavailable"),
            args.json,
            &progress,
            None,
        );
    };
    let keys = match load(args.keys_file.as_ref()) {
        Ok(keys) => keys,
        Err(cause) => return error("verify", cause, args.json, &progress, None),
    };
    progress.mark("input-preparation");
    let converter = crate::output_cli::validation(
        converter(
            &args.packager_bin,
            args.max_workers,
            args.decode,
            progress.clone(),
            cancellation.stop.clone(),
        ),
        args.manifest.manifest_profile,
        args.manifest.external_validator,
        crate::output_cli::manifest_tools(
            args.manifest
                .hls_validator_bin
                .as_deref()
                .unwrap_or("mediastreamvalidator"),
            args.manifest.dash_validator_bin.as_deref().unwrap_or("php"),
        ),
    );
    let execute =
        |command: &Converter| verify_current_output(command, args, &keys, &cancellation.stop);
    let (result, measurement) = if args.measure {
        let (result, measurement) = converter.measure(execute);
        (result, Some(measurement))
    } else {
        (execute(&converter), None)
    };
    let report = match result {
        Ok(report) => report,
        Err(cause) => return error("verify", cause, args.json, &progress, None),
    };
    if cancellation.stop.is_set() {
        return error(
            "verify",
            ConversionError("cancelled"),
            args.json,
            &progress,
            None,
        );
    }
    verification_result(&report, args.json, measurement.as_ref(), &progress)
}

fn verify_current_output(
    command: &Converter,
    args: &VerifyArgs,
    keys: &OperatorKeys,
    stop: &drmr_core::concurrency::Stop,
) -> Result<VerificationReport, ConversionError> {
    let output_keys = keys.output_verification_keys()?;
    let output_hls_keys = keys.output_hls_verification_keys()?;
    let output = args
        .output
        .as_deref()
        .expect("clap requires a direct output");
    let frozen = keys
        .signaling
        .as_ref()
        .map(|_| drmr_core::conversion::FrozenSource::capture(output, stop))
        .transpose()?;
    let checked_output = frozen
        .as_ref()
        .map_or(output, drmr_core::conversion::FrozenSource::entrypoint);
    let report = command.verify_with_output_checks(VerificationRequest {
        source: VerificationSource {
            input: args
                .source
                .as_deref()
                .expect("clap requires a direct source"),
            input_keys: &keys.input,
            hls_keys: &keys.hls_input,
        },
        output: VerificationSource {
            input: checked_output,
            input_keys: &output_keys,
            hls_keys: &output_hls_keys,
        },
    })?;
    if let Some(frozen) = &frozen {
        let observed = inspection::inspect(checked_output)
            .map_err(|_| ConversionError("invalid-input-media"))?;
        let format = if keys.hls_output.is_some() {
            OutputFormat::HlsTs
        } else {
            observed.format.into()
        };
        let target = match format {
            OutputFormat::HlsTs => TargetProtection::HlsSampleAes,
            OutputFormat::Hls => {
                let tracks = &observed
                    .details
                    .as_ref()
                    .ok_or(ConversionError("output-signaling-verification-failed"))?
                    .track_protection;
                if !tracks.is_empty()
                    && tracks.iter().all(|track| {
                        track.hls_key_methods == [inspection::HlsKeyMethod::SampleAesCtr]
                    })
                {
                    TargetProtection::Cenc
                } else if !tracks.is_empty()
                    && tracks
                        .iter()
                        .all(|track| track.hls_key_methods == [inspection::HlsKeyMethod::SampleAes])
                {
                    TargetProtection::Cbcs
                } else {
                    return Err(ConversionError("output-signaling-verification-failed"));
                }
            }
            OutputFormat::Dash => match observed.protection {
                inspection::Protection::Cenc => TargetProtection::Cenc,
                inspection::Protection::Cbcs => TargetProtection::Cbcs,
                _ => return Err(ConversionError("output-signaling-verification-failed")),
            },
            OutputFormat::Mp4 => {
                return Err(ConversionError("output-signaling-profile-not-supported"));
            }
        };
        command.verify_output_signaling(checked_output, format, target, keys)?;
        frozen.check_original().map_err(|cause| {
            if cause.0 == "cancelled" {
                cause
            } else {
                ConversionError("verification-output-changed")
            }
        })?;
    }
    Ok(report)
}

fn verification_result(
    report: &VerificationReport,
    as_json: bool,
    measurement: Option<&MeasurementReport>,
    progress: &Progress,
) -> ExitCode {
    if !report.passed {
        progress.diagnostic("verify", "verification-mismatch");
    }
    let mut value = serde_json::to_value(report).expect("verification report serializes");
    if !report.passed {
        let failure = error_value("verify", ConversionError("verification-mismatch"), progress);
        for key in ["command", "status", "error"] {
            value[key] = failure[key].clone();
        }
    }
    crate::reporting::measurements(&mut value, measurement);
    let result = progress.write_result(|| {
        crate::reporting::render(&value, as_json, || {
            writeln!(
                std::io::stdout().lock(),
                "Verification: {}.",
                if report.passed { "passed" } else { "failed" }
            )?;
            writeln!(
                std::io::stdout().lock(),
                "{}",
                decode_summary(report.decode_evidence)
            )
        })
    });
    if result.is_err() {
        progress.diagnostic("verify", "result-output-unavailable");
    } else if report.passed {
        progress.finish();
    }
    ExitCode::from(u8::from(result.is_err() || !report.passed))
}

#[cfg(test)]
mod processing_summary_tests {
    use super::*;

    #[test]
    fn unrepresentable_nominal_dash_recommends_a_new_timeline_plan() {
        assert_eq!(
            error_hint("dash-nominal-duration-not-representable"),
            Some(
                "The retained segment boundaries cannot use duration-based DASH addressing. Create a new plan using --dash-addressing template-timeline."
            )
        );
    }

    #[test]
    fn resolved_mode_and_boundaries_are_printed_only_when_recorded() {
        use inspection::{ActualProcessing, InputPreparation, ProcessingRouteId};
        for (route, boundaries) in [
            (
                ProcessingRouteId::Fmp4Segments,
                "original segment boundaries preserved",
            ),
            (
                ProcessingRouteId::Fmp4HlsPresentation,
                "output segmented again",
            ),
            (ProcessingRouteId::ProgressiveMp4, "no output segmentation"),
        ] {
            let mut actual = ActualProcessing::new(route, InputPreparation::CompleteFile);
            let mut bytes = Vec::new();
            processing_text(&mut bytes, &actual).unwrap();
            let text = String::from_utf8(bytes).unwrap();
            assert!(text.contains(&format!(
                "Processing mode: {}",
                actual.mode.unwrap().as_str()
            )));
            assert!(text.contains(&format!("Segment boundaries: {boundaries}")));
            actual.mode = None;
            actual.boundaries = None;
            let mut bytes = Vec::new();
            processing_text(&mut bytes, &actual).unwrap();
            let text = String::from_utf8(bytes).unwrap();
            assert!(!text.contains("Processing mode:"));
            assert!(!text.contains("Segment boundaries:"));
            assert!(text.contains(route.as_str()));
        }
    }
}
