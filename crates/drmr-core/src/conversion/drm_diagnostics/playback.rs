//! An operator's playback receipt can accompany a diagnostic report.

use crate::conversion::ConversionError;
use serde::{Deserialize, Serialize};

/// Bound the receipt before deserializing its fields.
pub const MAX_PLAYBACK_RECEIPT_BYTES: usize = 4 * 1024;

/// The origin of the playback observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PlaybackReceiptSource {
    OperatorReported,
}

/// EME key system identifiers accepted in version 1 receipts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlaybackKeySystem {
    #[serde(rename = "org.w3.clearkey")]
    ClearKey,
    #[serde(rename = "com.widevine.alpha")]
    Widevine,
    #[serde(rename = "com.microsoft.playready")]
    PlayReady,
    #[serde(rename = "com.apple.fps")]
    FairPlay,
}

impl PlaybackKeySystem {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClearKey => "org.w3.clearkey",
            Self::Widevine => "com.widevine.alpha",
            Self::PlayReady => "com.microsoft.playready",
            Self::FairPlay => "com.apple.fps",
        }
    }
}

/// The outcome reported by the operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PlaybackOutcome {
    Played,
    Failed,
}

impl PlaybackOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Played => "played",
            Self::Failed => "failed",
        }
    }
}

/// External playback observation associated with the inspected metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorPlaybackReceipt {
    pub schema_version: u8,
    pub source: PlaybackReceiptSource,
    /// Digest of the inspected manifest and initialization metadata.
    pub metadata_sha256: String,
    pub key_system: PlaybackKeySystem,
    pub outcome: PlaybackOutcome,
}

/// Read a version 1 receipt and bind it to the current diagnostic's metadata digest.
/// The playback observation itself comes from the operator.
pub fn validate(
    bytes: &[u8],
    metadata_sha256: Option<&str>,
) -> Result<OperatorPlaybackReceipt, ConversionError> {
    if bytes.len() > MAX_PLAYBACK_RECEIPT_BYTES {
        return Err(ConversionError("playback-receipt-size-limit"));
    }
    let invalid = ConversionError("playback-receipt-invalid");
    let receipt: OperatorPlaybackReceipt = serde_json::from_slice(bytes).map_err(|_| invalid)?;
    if receipt.schema_version != 1 || !canonical_digest(&receipt.metadata_sha256) {
        return Err(invalid);
    }
    let expected = metadata_sha256
        .filter(|value| canonical_digest(value))
        .ok_or(ConversionError("playback-receipt-metadata-unavailable"))?;
    if receipt.metadata_sha256 != expected {
        return Err(ConversionError("playback-receipt-digest-mismatch"));
    }
    Ok(receipt)
}

fn canonical_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn receipt(digest: &str) -> String {
        format!(
            r#"{{"schema_version":1,"source":"operator-reported","metadata_sha256":"{digest}","key_system":"org.w3.clearkey","outcome":"played"}}"#
        )
    }

    #[test]
    fn validates_a_strict_receipt_bound_to_the_exact_metadata_digest() {
        let bytes = receipt(DIGEST);
        let evidence = validate(bytes.as_bytes(), Some(DIGEST)).unwrap();
        assert_eq!(evidence.key_system, PlaybackKeySystem::ClearKey);
        assert_eq!(evidence.key_system.as_str(), "org.w3.clearkey");
        assert_eq!(evidence.outcome, PlaybackOutcome::Played);
        assert_eq!(evidence.metadata_sha256, DIGEST);
        assert_eq!(
            serde_json::to_value(evidence).unwrap(),
            serde_json::from_str::<serde_json::Value>(&bytes).unwrap()
        );
        let other = format!("1{}", &DIGEST[1..]);
        assert_eq!(
            validate(bytes.as_bytes(), Some(&other)),
            Err(ConversionError("playback-receipt-digest-mismatch"))
        );
        for missing in [None, Some("bad"), Some(&DIGEST.to_ascii_uppercase())] {
            assert_eq!(
                validate(bytes.as_bytes(), missing),
                Err(ConversionError("playback-receipt-metadata-unavailable"))
            );
        }
    }

    #[test]
    fn rejects_malformed_or_unrecognized_receipts_with_fixed_errors() {
        let good = receipt(DIGEST);
        for bad in [
            receipt(&DIGEST.to_ascii_uppercase()),
            receipt(&DIGEST[1..]),
            receipt(&format!("{DIGEST}0")),
            receipt(&DIGEST.replace('a', "g")),
            good.replace(":1,", ":2,"),
            good.replace("operator-reported", "verified"),
            good.replace("org.w3.clearkey", "https://sensitive.invalid"),
            good.replace("played", "verified"),
            good.replace("\"outcome\":\"played\"", "\"outcome\":true"),
            good.replace(",\"outcome\":\"played\"", ""),
            good.replace(':', "="),
            format!(
                "{}{}",
                good.trim_end_matches('}'),
                r#","url":"https://sensitive.invalid"}"#
            ),
            format!(
                "{}{}",
                good.trim_end_matches('}'),
                r#","outcome":"failed"}"#
            ),
            format!("{good} true"),
        ] {
            assert_eq!(
                validate(bad.as_bytes(), Some(DIGEST)),
                Err(ConversionError("playback-receipt-invalid"))
            );
        }
        let oversized = vec![b' '; MAX_PLAYBACK_RECEIPT_BYTES + 1];
        assert_eq!(
            validate(&oversized, Some(DIGEST)),
            Err(ConversionError("playback-receipt-size-limit"))
        );
    }

    #[test]
    fn preserves_a_reported_failure_as_a_failure() {
        let receipt = receipt(DIGEST).replace("played", "failed");
        let evidence = validate(receipt.as_bytes(), Some(DIGEST)).unwrap();
        assert_eq!(evidence.outcome, PlaybackOutcome::Failed);
        assert_eq!(evidence.outcome.as_str(), "failed");
    }
}
