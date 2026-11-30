//! Read only MP4 metadata boxes; media payloads are skipped rather than buffered.

use super::{
    Evidence, Finding, InputFormat, Inspection, InspectionError, Pattern, Protection, Track,
    TrackKind, drm_data,
};
use crate::mp4::{self, FourCc, Mp4Box, SampleEntry};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const MAX_METADATA_BYTES: u64 = 16 * 1024 * 1024;
const MAX_TOP_LEVEL_BOXES: usize = 100_000;
// Keep the tree, sample descriptions and report within the metadata memory claim.
const MAX_METADATA_BOXES: usize = 16_384;

#[cfg(test)]
mod tests;

#[cfg(all(test, feature = "lean-conformance"))]
mod lean_budget;

fn metadata_bytes(path: &Path) -> Result<Vec<u8>, InspectionError> {
    let file = File::open(path).map_err(|_| InspectionError("input-unreadable"))?;
    movie_bytes(file, None, MAX_METADATA_BYTES, MAX_TOP_LEVEL_BOXES)
}

fn movie_bytes(
    file: File,
    range: Option<(u64, u64)>,
    max_bytes: u64,
    max_boxes: usize,
) -> Result<Vec<u8>, InspectionError> {
    selected_metadata_bytes(file, range, max_bytes, max_boxes, None)
}

/// Read the movie box and top-level PSSH boxes in source order.
/// Charge each selected box before reading its payload.
pub(crate) fn drm_initialization_bytes(
    file: File,
    range: Option<(u64, u64)>,
    remaining: &mut u64,
    max_boxes: usize,
) -> Result<Vec<u8>, InspectionError> {
    selected_metadata_bytes(file, range, MAX_METADATA_BYTES, max_boxes, Some(remaining))
}

fn selected_metadata_bytes(
    mut file: File,
    range: Option<(u64, u64)>,
    max_bytes: u64,
    max_boxes: usize,
    mut shared_budget: Option<&mut u64>,
) -> Result<Vec<u8>, InspectionError> {
    let length = file
        .metadata()
        .map_err(|_| InspectionError("input-unreadable"))?
        .len();
    let (mut position, end) = if let Some((start, last)) = range {
        if start > last || last >= length {
            return Err(InspectionError("invalid-initialization-range"));
        }
        (start, last + 1)
    } else {
        (0, length)
    };
    file.seek(SeekFrom::Start(position))
        .map_err(|_| InspectionError("input-unreadable"))?;
    let max_bytes = max_bytes.min(MAX_METADATA_BYTES);
    let mut bytes = Vec::new();
    let mut moov_count = 0;
    let mut count = 0;
    while position < end {
        count += 1;
        if count > max_boxes {
            return Err(InspectionError("mp4-box-count-limit"));
        }
        if end - position < 8 {
            return Err(InspectionError("invalid-mp4-box"));
        }
        let mut fixed = [0_u8; 8];
        file.read_exact(&mut fixed)
            .map_err(|_| InspectionError("invalid-mp4-box"))?;
        let size32 = u32::from_be_bytes(fixed[..4].try_into().expect("four bytes"));
        let kind = &fixed[4..];
        let mut header = fixed.to_vec();
        let size = match size32 {
            0 => end - position,
            1 => {
                if end - position < 16 {
                    return Err(InspectionError("invalid-mp4-box"));
                }
                let mut large = [0_u8; 8];
                file.read_exact(&mut large)
                    .map_err(|_| InspectionError("invalid-mp4-box"))?;
                header.extend(large);
                u64::from_be_bytes(large)
            }
            size => u64::from(size),
        };
        if size < header.len() as u64 || size > end - position {
            return Err(InspectionError("invalid-mp4-box"));
        }
        if kind == b"moov" {
            moov_count += 1;
            if moov_count > 1 {
                return Err(InspectionError("multiple-mp4-movie-boxes"));
            }
        }
        if kind == b"moov" || (shared_budget.is_some() && kind == b"pssh") {
            let limit = InspectionError("mp4-metadata-size-limit");
            if size > max_bytes - bytes.len() as u64 {
                return Err(limit);
            }
            if let Some(remaining) = shared_budget.as_deref_mut() {
                *remaining = remaining.checked_sub(size).ok_or(limit)?;
            }
            // Preserve the box extent when size zero refers to the end of the selected range.
            if size32 == 0 {
                header[..4]
                    .copy_from_slice(&u32::try_from(size).expect("bounded size").to_be_bytes());
            }
            bytes.extend(header);
            let remaining =
                usize::try_from(size - if size32 == 1 { 16 } else { 8 }).expect("bounded size");
            let start = bytes.len();
            bytes.resize(start + remaining, 0);
            file.read_exact(&mut bytes[start..])
                .map_err(|_| InspectionError("invalid-mp4-box"))?;
        }
        position += size;
        file.seek(SeekFrom::Start(position))
            .map_err(|_| InspectionError("input-unreadable"))?;
    }
    if moov_count == 0 {
        return Err(InspectionError("mp4-initialization-missing"));
    }
    Ok(bytes)
}

fn kind(format: [u8; 4]) -> TrackKind {
    match &format {
        b"avc1" | b"avc3" | b"hvc1" | b"hev1" | b"av01" | b"vp09" | b"encv" => TrackKind::Video,
        b"mp4a" | b"ac-3" | b"ec-3" | b"Opus" | b"fLaC" | b"enca" => TrackKind::Audio,
        b"wvtt" | b"stpp" => TrackKind::Text,
        _ => TrackKind::Unknown,
    }
}

fn protection(entry: &SampleEntry, has_sinf: bool) -> Protection {
    if !has_sinf && !matches!(&entry.format, b"encv" | b"enca") {
        return if kind(entry.format) == TrackKind::Unknown {
            Protection::Unknown
        } else {
            Protection::Clear
        };
    }
    let (Some(scheme), Some(tenc)) = (&entry.scheme, &entry.tenc) else {
        return Protection::Unknown;
    };
    if tenc.version > 1 || tenc.default_is_protected != 1 {
        return Protection::Unknown;
    }
    let valid_iv = match tenc.default_per_sample_iv_size {
        0 => tenc
            .default_constant_iv
            .as_ref()
            .is_some_and(|iv| matches!(iv.len(), 8 | 16)),
        8 | 16 => true,
        _ => false,
    };
    if !valid_iv {
        return Protection::Unknown;
    }
    match &scheme.scheme_type {
        b"cenc" => Protection::Cenc,
        b"cbcs" => Protection::Cbcs,
        b"cens" => Protection::Cens,
        b"cbc1" => Protection::Cbc1,
        _ => Protection::Unknown,
    }
}

pub(super) fn inspect_mp4(path: &Path) -> Result<Inspection, InspectionError> {
    inspect_metadata(&metadata_bytes(path)?)
}

pub(super) fn inspect_metadata(bytes: &[u8]) -> Result<Inspection, InspectionError> {
    inspect_metadata_with_checks(bytes, false)
}

/// Inspect retained initialization boxes, requiring unambiguous protection fields.
pub(crate) fn inspect_drm_initialization(bytes: &[u8]) -> Result<Inspection, InspectionError> {
    inspect_metadata_with_checks(bytes, true)
}

fn inspect_metadata_with_checks(
    bytes: &[u8],
    strict_initialization: bool,
) -> Result<Inspection, InspectionError> {
    if bytes.len() as u64 > MAX_METADATA_BYTES {
        return Err(InspectionError("mp4-metadata-size-limit"));
    }
    let boxes = mp4::parse_boxes_with_limit(bytes, MAX_METADATA_BOXES).map_err(|cause| {
        InspectionError(if cause.0 == "mp4-box-count-limit" {
            cause.0
        } else {
            "invalid-mp4-metadata"
        })
    })?;
    let walked = mp4::walk(&boxes);
    let descriptions = walked
        .iter()
        .copied()
        .filter(|item| item.kind() == *b"stsd");
    if strict_initialization {
        check_sample_tables(bytes, &boxes, descriptions.clone().count())?;
    }
    let entries = mp4::sample_entries_from_boxes(bytes, &boxes);
    if entries.is_empty() {
        return Err(InspectionError("mp4-sample-descriptions-missing"));
    }
    let mut findings = vec![Finding::new("media-samples-not-verified")];
    let mut tracks = Vec::new();
    let descriptions = descriptions.flat_map(|item| &item.children);
    for (index, (entry, raw)) in entries.iter().zip(descriptions).enumerate() {
        let protected = protection(
            entry,
            raw.children.iter().any(|child| child.kind() == *b"sinf"),
        );
        if protected == Protection::Unknown {
            findings.push(Finding::new("unrecognized-or-incomplete-sample-protection"));
        }
        let codec = entry.original_format.unwrap_or(entry.format);
        tracks.push(Track {
            id: format!("sample-description-{}", index + 1),
            kind: kind(codec),
            codec: Some(mp4::fourcc_text(&codec)),
            protection: protected,
            key_ids: entry
                .tenc
                .as_ref()
                .filter(|item| item.default_is_protected == 1)
                .map_or_else(Vec::new, |item| vec![hex::encode(item.default_kid)]),
            pattern: entry.tenc.as_ref().map(|item| Pattern {
                encrypted_blocks: item.default_crypt_byte_block,
                clear_blocks: item.default_skip_byte_block,
            }),
        });
    }
    let mut systems = Vec::new();
    for item in walked.iter().filter(|item| item.kind() == *b"pssh") {
        let payload = item.header.payload(bytes);
        let pssh = if strict_initialization {
            drm_data::parse_pssh_payload(payload)
        } else {
            mp4::Pssh::parse(payload)
        };
        match pssh {
            Some(pssh) => systems.push(match pssh.system_id {
                crate::playready::WIDEVINE_SYSTEM_ID => "widevine".into(),
                crate::playready::PLAYREADY_SYSTEM_ID => "playready".into(),
                value => hex::encode(value),
            }),
            None if strict_initialization => {
                return Err(InspectionError("initialization-pssh-invalid"));
            }
            None => findings.push(Finding::new("invalid-pssh")),
        }
    }
    if walked
        .iter()
        .any(|item| matches!(&item.kind(), b"sgpd" | b"sbgp"))
    {
        findings.push(Finding::new("sample-groups-not-verified"));
    }
    Ok(Inspection::new(
        InputFormat::Mp4,
        Evidence::ContainerMetadata,
        tracks,
        systems,
        findings,
    )
    .with_details(super::PeriodCount::not_applicable()))
}

fn check_sample_tables(
    bytes: &[u8],
    boxes: &[Mp4Box],
    description_count: usize,
) -> Result<(), InspectionError> {
    let mut level: Vec<_> = boxes
        .iter()
        .filter(|item| item.kind() == *b"moov")
        .collect();
    for kind in [*b"trak", *b"mdia", *b"minf", *b"stbl"] {
        level = level
            .into_iter()
            .flat_map(|item| &item.children)
            .filter(|item| item.kind() == kind)
            .collect();
    }
    let mut found = 0;
    for table in level {
        if let Some(description) = unique_child(table, *b"stsd")? {
            check_sample_description(bytes, description)?;
            found += 1;
        }
    }
    if found != description_count {
        return Err(InspectionError(
            "initialization-sample-description-location-invalid",
        ));
    }
    Ok(())
}

fn check_sample_description(bytes: &[u8], stsd: &Mp4Box) -> Result<(), InspectionError> {
    let declared = stsd
        .header
        .payload(bytes)
        .get(4..8)
        .and_then(|field| field.try_into().ok())
        .map(u32::from_be_bytes);
    if declared != u32::try_from(stsd.children.len()).ok() {
        return Err(InspectionError(
            "initialization-sample-description-count-invalid",
        ));
    }
    let invalid = InspectionError("initialization-sample-protection-invalid");
    for entry in &stsd.children {
        if !mp4::sample_entry_prefix_complete(bytes, &entry.header) {
            return Err(InspectionError("initialization-sample-entry-incomplete"));
        }
        if let Some(sinf) = unique_child(entry, *b"sinf")? {
            let wrapper = entry.kind();
            let original: Option<FourCc> = unique_child(sinf, *b"frma")?
                .map(|item| item.header.payload(bytes).try_into().map_err(|_| invalid))
                .transpose()?;
            if (matches!(&wrapper, b"encv" | b"enca")
                && !original.is_some_and(|format| {
                    !matches!(&format, b"encv" | b"enca") && kind(format) == kind(wrapper)
                }))
                || unique_child(sinf, *b"schm")?
                    .is_some_and(|item| !valid_scheme_box(item.header.payload(bytes)))
            {
                return Err(invalid);
            }
            if let Some(schi) = unique_child(sinf, *b"schi")?
                && unique_child(schi, *b"tenc")?
                    .is_some_and(|item| !valid_track_encryption_box(item.header.payload(bytes)))
            {
                return Err(invalid);
            }
        }
    }
    Ok(())
}

fn valid_scheme_box(payload: &[u8]) -> bool {
    let [0, 0, 0, flags, body @ ..] = payload else {
        return false;
    };
    let Some(uri) = body.get(8..) else {
        return false;
    };
    match flags {
        0 => uri.is_empty(),
        1 => uri
            .strip_suffix(&[0])
            .is_some_and(|value| !value.contains(&0)),
        _ => false,
    }
}

fn valid_track_encryption_box(payload: &[u8]) -> bool {
    if payload.len() < 24
        || payload[0] > 1
        || payload[1..5] != [0; 4]
        || (payload[0] == 0 && payload[5] != 0)
    {
        return false;
    }
    match (payload[6], payload[7]) {
        (0, 0) | (1, 8 | 16) => payload.len() == 24,
        (1, 0) => payload
            .get(24)
            .is_some_and(|size| matches!(size, 8 | 16) && payload.len() == 25 + usize::from(*size)),
        _ => false,
    }
}

fn unique_child(parent: &Mp4Box, kind: FourCc) -> Result<Option<&Mp4Box>, InspectionError> {
    let mut children = parent.children.iter().filter(|child| child.kind() == kind);
    let found = children.next();
    if children.next().is_some() {
        return Err(InspectionError(
            "initialization-sample-protection-ambiguous",
        ));
    }
    Ok(found)
}
