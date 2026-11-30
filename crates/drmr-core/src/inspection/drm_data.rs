//! Inspection of standalone DRM metadata.

use super::InspectionError;
use crate::{mp4, playready, pycompat};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use roxmltree::Node;
use serde::Serialize;
use std::{borrow::Cow, str::FromStr};

/// Maximum decoded size of one standalone input.
pub const MAX_DRM_DATA_BYTES: usize = 64 * 1024;

/// Maximum size before decoding, including space for a CRLF after full-size hex input.
pub const MAX_DRM_DATA_INPUT_BYTES: usize = 2 * MAX_DRM_DATA_BYTES + 2;

const WRMHEADER_NS: &str = "http://schemas.microsoft.com/DRM/2007/03/PlayReadyHeader";
const SIZE_LIMIT: InspectionError = InspectionError("drm-data-size-limit");
const ENCODING_INVALID: InspectionError = InspectionError("drm-data-encoding-invalid");

/// Metadata format selected by the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DrmDataKind {
    /// A single complete ISO BMFF `pssh` box.
    Pssh,
    /// A `PlayReady` Object carrying a single WRMHEADER record.
    PlayreadyPro,
    /// A KID in UUID byte order.
    KidUuid,
    /// A KID in the `PlayReady` little-endian GUID byte order.
    KidPlayready,
}

impl DrmDataKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pssh => "pssh",
            Self::PlayreadyPro => "playready-pro",
            Self::KidUuid => "kid-uuid",
            Self::KidPlayready => "kid-playready",
        }
    }
}

impl FromStr for DrmDataKind {
    type Err = InspectionError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "pssh" => Ok(Self::Pssh),
            "playready-pro" => Ok(Self::PlayreadyPro),
            "kid-uuid" => Ok(Self::KidUuid),
            "kid-playready" => Ok(Self::KidPlayready),
            _ => Err(InspectionError("drm-data-kind-invalid")),
        }
    }
}

/// Explicit encoding of the input bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrmDataEncoding {
    /// Raw bytes.
    Binary,
    /// Hexadecimal bytes.
    Hex,
    /// Standard base64 with padding where required.
    Base64,
    /// Hyphenated UUID text, for `KidUuid` only.
    Text,
}

impl DrmDataEncoding {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Binary => "binary",
            Self::Hex => "hex",
            Self::Base64 => "base64",
            Self::Text => "text",
        }
    }
}

impl FromStr for DrmDataEncoding {
    type Err = InspectionError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "binary" => Ok(Self::Binary),
            "hex" => Ok(Self::Hex),
            "base64" => Ok(Self::Base64),
            "text" => Ok(Self::Text),
            _ => Err(ENCODING_INVALID),
        }
    }
}

/// Whether the inspected fields disclosed any KIDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DrmKeyIdEvidence {
    Observed,
    NotObserved,
}

/// Supported WRMHEADER versions. The report carries a fixed label for each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum PlayreadyHeaderVersion {
    #[serde(rename = "4.0.0.0")]
    V40,
    #[serde(rename = "4.1.0.0")]
    V41,
    #[serde(rename = "4.2.0.0")]
    V42,
    #[serde(rename = "4.3.0.0")]
    V43,
}

impl PlayreadyHeaderVersion {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::V40 => "4.0.0.0",
            Self::V41 => "4.1.0.0",
            Self::V42 => "4.2.0.0",
            Self::V43 => "4.3.0.0",
        }
    }
}

/// Standalone signaling metadata. All identifiers use lowercase hyphenated UUID notation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DrmDataReport {
    pub schema_version: u32,
    pub format: DrmDataKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pssh_version: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playready_header_version: Option<PlayreadyHeaderVersion>,
    pub key_ids: Vec<String>,
    pub key_id_evidence: DrmKeyIdEvidence,
}

/// Inspect a complete metadata value. System-specific PSSH data is opaque.
/// Hex, base64 and UUID text may have surrounding ASCII whitespace.
pub fn inspect(
    kind: DrmDataKind,
    encoding: DrmDataEncoding,
    bytes: &[u8],
) -> Result<DrmDataReport, InspectionError> {
    if encoding == DrmDataEncoding::Text && kind != DrmDataKind::KidUuid {
        return Err(InspectionError("drm-data-encoding-unsupported"));
    }
    let decoded = decode(encoding, bytes)?;
    let mut report = DrmDataReport {
        schema_version: 1,
        format: kind,
        system_id: None,
        pssh_version: None,
        playready_header_version: None,
        key_ids: Vec::new(),
        key_id_evidence: DrmKeyIdEvidence::NotObserved,
    };
    match kind {
        DrmDataKind::Pssh => {
            let pssh = parse_pssh(&decoded).ok_or(InspectionError("pssh-invalid"))?;
            report.system_id = Some(uuid_text(pssh.system_id));
            report.pssh_version = Some(pssh.version);
            report.key_ids = pssh.kids.into_iter().map(uuid_text).collect();
        }
        DrmDataKind::PlayreadyPro => {
            let (version, kids) =
                parse_playready_pro(&decoded).ok_or(InspectionError("playready-pro-invalid"))?;
            report.system_id = Some(uuid_text(playready::PLAYREADY_SYSTEM_ID));
            report.playready_header_version = Some(version);
            report.key_ids = kids;
        }
        DrmDataKind::KidUuid | DrmDataKind::KidPlayready => {
            let uuid = match encoding {
                DrmDataEncoding::Text => parse_uuid_text(&decoded),
                _ => decoded.as_ref().try_into().ok(),
            }
            .ok_or(InspectionError("kid-invalid"))?;
            let uuid = if kind == DrmDataKind::KidPlayready {
                guid_to_uuid(uuid)
            } else {
                uuid
            };
            report.key_ids.push(uuid_text(uuid));
        }
    }
    if !report.key_ids.is_empty() {
        report.key_id_evidence = DrmKeyIdEvidence::Observed;
    }
    Ok(report)
}

fn decode(encoding: DrmDataEncoding, bytes: &[u8]) -> Result<Cow<'_, [u8]>, InspectionError> {
    if bytes.len() > MAX_DRM_DATA_INPUT_BYTES {
        return Err(SIZE_LIMIT);
    }
    let decoded = match encoding {
        DrmDataEncoding::Binary => Cow::Borrowed(bytes),
        DrmDataEncoding::Text => Cow::Borrowed(bytes.trim_ascii()),
        DrmDataEncoding::Hex => {
            Cow::Owned(hex::decode(bytes.trim_ascii()).map_err(|_| ENCODING_INVALID)?)
        }
        DrmDataEncoding::Base64 => Cow::Owned(
            STANDARD
                .decode(bytes.trim_ascii())
                .map_err(|_| ENCODING_INVALID)?,
        ),
    };
    if decoded.len() > MAX_DRM_DATA_BYTES {
        return Err(SIZE_LIMIT);
    }
    Ok(decoded)
}

fn parse_pssh(bytes: &[u8]) -> Option<mp4::Pssh> {
    let boxes = mp4::parse_boxes_with_limit(bytes, 1).ok()?;
    let header = &boxes.first()?.header;
    if header.kind != *b"pssh" {
        return None;
    }
    parse_pssh_payload(header.payload(bytes))
}

pub(super) fn parse_pssh_payload(payload: &[u8]) -> Option<mp4::Pssh> {
    // Enforce version, reserved flags and exact payload length before using the MP4 reader.
    let data_length_offset = match payload.first_chunk::<4>()? {
        [0, 0, 0, 0] => 20,
        [1, 0, 0, 0] => {
            let count = u32::from_be_bytes(payload.get(20..24)?.try_into().ok()?);
            usize::try_from(count)
                .ok()?
                .checked_mul(16)?
                .checked_add(24)?
        }
        _ => return None,
    };
    let (length, data) = payload
        .get(data_length_offset..)?
        .split_first_chunk::<4>()?;
    if usize::try_from(u32::from_be_bytes(*length)).ok() != Some(data.len()) {
        return None;
    }
    mp4::Pssh::parse(payload)
}

fn parse_playready_pro(bytes: &[u8]) -> Option<(PlayreadyHeaderVersion, Vec<String>)> {
    // Reuse the exact record framing, UTF-16 decoding and bounded XML parser.
    let pro = playready::parse_pro(&STANDARD.encode(bytes)).ok()?;
    let xml = pycompat::xml_line_ends(pro.wrmheader_xml.trim_start_matches('\u{feff}'));
    let document = pycompat::etree_parse(&xml).ok()?;
    let header = document.root_element();
    if !header.has_tag_name((WRMHEADER_NS, "WRMHEADER")) {
        return None;
    }
    let version = match header.attribute("version")? {
        "4.0.0.0" => PlayreadyHeaderVersion::V40,
        "4.1.0.0" => PlayreadyHeaderVersion::V41,
        "4.2.0.0" => PlayreadyHeaderVersion::V42,
        "4.3.0.0" => PlayreadyHeaderVersion::V43,
        _ => return None,
    };
    // Read the version's KID fields. Arbitrary elements inside custom attributes are opaque.
    let ancestors: &[&str] = match version {
        PlayreadyHeaderVersion::V40 => &["DATA", "WRMHEADER"],
        PlayreadyHeaderVersion::V41 => &["PROTECTINFO", "DATA", "WRMHEADER"],
        PlayreadyHeaderVersion::V42 | PlayreadyHeaderVersion::V43 => {
            &["KIDS", "PROTECTINFO", "DATA", "WRMHEADER"]
        }
    };
    let mut kids = Vec::new();
    for node in header
        .descendants()
        .filter(|node| node.has_tag_name((WRMHEADER_NS, "KID")))
    {
        let path = node
            .ancestors()
            .skip(1)
            .filter(Node::is_element)
            .map(|parent| {
                let tag = parent.tag_name();
                (tag.namespace(), tag.name())
            });
        if !path.eq(ancestors.iter().map(|&name| (Some(WRMHEADER_NS), name))) {
            continue;
        }
        let value = match version {
            PlayreadyHeaderVersion::V40 => node.text(),
            _ => node.attribute("VALUE"),
        }?;
        let guid = STANDARD.decode(value.trim_ascii()).ok()?.try_into().ok()?;
        kids.push(uuid_text(guid_to_uuid(guid)));
    }
    Some((version, kids))
}

fn parse_uuid_text(bytes: &[u8]) -> Option<[u8; 16]> {
    if bytes.len() != 36
        || bytes.iter().enumerate().any(|(index, &byte)| {
            if [8, 13, 18, 23].contains(&index) {
                byte != b'-'
            } else {
                !byte.is_ascii_hexdigit()
            }
        })
    {
        return None;
    }
    let hex: Vec<u8> = bytes.iter().copied().filter(|&byte| byte != b'-').collect();
    let mut uuid = [0; 16];
    hex::decode_to_slice(hex, &mut uuid).ok()?;
    Some(uuid)
}

fn guid_to_uuid(mut guid: [u8; 16]) -> [u8; 16] {
    // GUID stores the 32-bit field and the next two 16-bit fields little-endian.
    guid[..4].reverse();
    guid[4..6].reverse();
    guid[6..8].reverse();
    guid
}

fn uuid_text(uuid: [u8; 16]) -> String {
    let hex = hex::encode(uuid);
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

#[cfg(test)]
mod tests;

#[cfg(all(test, feature = "lean-conformance"))]
mod lean_kid;
