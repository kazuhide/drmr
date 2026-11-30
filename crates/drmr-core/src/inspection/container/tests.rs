use super::*;
use crate::playready::{PLAYREADY_SYSTEM_ID, WIDEVINE_SYSTEM_ID, build_pssh_box};
use std::io::Write;

fn atom(kind: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = u32::try_from(8 + payload.len()).unwrap();
    [size.to_be_bytes().as_slice(), &kind, payload].concat()
}

fn container(kind: [u8; 4], parts: &[Vec<u8>]) -> Vec<u8> {
    atom(kind, &parts.concat())
}

fn scheme(kind: [u8; 4]) -> Vec<u8> {
    atom(
        *b"schm",
        &[&[0; 4], kind.as_slice(), &[0, 1, 0, 0]].concat(),
    )
}

fn encryption(kid: u8) -> Vec<u8> {
    atom(
        *b"tenc",
        &[&[0, 0, 0, 0, 0, 0, 1, 8], &[kid; 16][..]].concat(),
    )
}

fn sinf() -> Vec<u8> {
    container(
        *b"sinf",
        &[
            atom(*b"frma", b"avc1"),
            scheme(*b"cenc"),
            container(*b"schi", &[encryption(1)]),
        ],
    )
}

fn sample_entry(parts: &[Vec<u8>]) -> Vec<u8> {
    atom(*b"encv", &[&[0; 78], parts.concat().as_slice()].concat())
}

fn movie(entry: &[u8], count: u32) -> Vec<u8> {
    [b"stbl", b"minf", b"mdia", b"trak", b"moov"]
        .into_iter()
        .fold(description(entry, count), |bytes, kind| atom(*kind, &bytes))
}

fn description(entry: &[u8], count: u32) -> Vec<u8> {
    atom(
        *b"stsd",
        &[&[0; 4], count.to_be_bytes().as_slice(), entry].concat(),
    )
}

#[test]
fn diagnostic_pssh_requires_an_exact_supported_full_box() {
    let moov = movie(&sample_entry(&[sinf()]), 1);
    let v0 = build_pssh_box(&WIDEVINE_SYSTEM_ID, b"opaque").unwrap();
    let mut flags = v0.clone();
    flags[11] = 1;
    let mut trailing = v0.clone();
    trailing[3] += 1;
    trailing.push(0);
    let v2 = atom(
        *b"pssh",
        &[&[2, 0, 0, 0], WIDEVINE_SYSTEM_ID.as_slice(), &[0; 8]].concat(),
    );
    for invalid in [flags, trailing, v2] {
        let bytes = [moov.as_slice(), invalid.as_slice()].concat();
        assert_eq!(inspect_metadata(&bytes).unwrap().drm_systems, ["widevine"]);
        assert_eq!(
            inspect_drm_initialization(&bytes),
            Err(InspectionError("initialization-pssh-invalid"))
        );
    }

    let bytes = [moov, v0].concat();
    assert_eq!(
        inspect_drm_initialization(&bytes).unwrap().drm_systems,
        ["widevine"]
    );
}

#[test]
fn diagnostic_stsd_requires_the_declared_count_to_match_its_children() {
    for count in [0, 2, u32::MAX] {
        let bytes = movie(&sample_entry(&[sinf()]), count);
        assert_eq!(inspect_metadata(&bytes).unwrap().tracks.len(), 1);
        assert_eq!(
            inspect_drm_initialization(&bytes),
            Err(InspectionError(
                "initialization-sample-description-count-invalid"
            ))
        );
    }
}

#[test]
fn diagnostic_uses_only_real_sample_table_descriptions() {
    let sample = description(&sample_entry(&[sinf()]), 1);
    let bytes = container(*b"moov", &[container(*b"udta", &[sample])]);
    assert_eq!(
        inspect_metadata(&bytes).unwrap().protection,
        Protection::Cenc
    );
    assert_eq!(
        inspect_drm_initialization(&bytes),
        Err(InspectionError(
            "initialization-sample-description-location-invalid"
        ))
    );
}

#[test]
fn diagnostic_rejects_an_incomplete_sample_entry_prefix() {
    for (kind, payload_size) in [(*b"avc1", 77), (*b"mp4a", 27)] {
        let bytes = movie(&atom(kind, &vec![0; payload_size]), 1);
        assert_eq!(
            inspect_drm_initialization(&bytes),
            Err(InspectionError("initialization-sample-entry-incomplete"))
        );
    }
}

#[test]
fn diagnostic_requires_original_format_for_a_protected_sample_entry() {
    let protection = container(
        *b"sinf",
        &[scheme(*b"cenc"), container(*b"schi", &[encryption(1)])],
    );
    for kind in [*b"encv", *b"avc1"] {
        let entry = atom(kind, &[&[0; 78], protection.as_slice()].concat());
        let bytes = movie(&entry, 1);
        assert_eq!(
            inspect_metadata(&bytes).unwrap().protection,
            Protection::Cenc
        );
        assert_eq!(
            inspect_drm_initialization(&bytes),
            Err(InspectionError("initialization-sample-protection-invalid"))
        );
    }
}

#[test]
fn diagnostic_requires_the_original_format_to_agree_with_the_wrapper_role() {
    for (wrapper, prefix, original) in [
        (*b"encv", 78, *b"mp4a"),
        (*b"enca", 28, *b"avc1"),
        (*b"encv", 78, *b"encv"),
        (*b"dvh1", 78, *b"ac-4"),
    ] {
        let protection = container(
            *b"sinf",
            &[
                atom(*b"frma", &original),
                scheme(*b"cenc"),
                container(*b"schi", &[encryption(1)]),
            ],
        );
        let sample = atom(wrapper, &[&vec![0; prefix], protection.as_slice()].concat());
        let bytes = movie(&sample, 1);
        assert_eq!(
            inspect_metadata(&bytes).unwrap().protection,
            Protection::Cenc
        );
        assert_eq!(
            inspect_drm_initialization(&bytes),
            Err(InspectionError("initialization-sample-protection-invalid"))
        );
    }
}

#[test]
fn diagnostic_requires_exact_protection_box_framing() {
    let normal_scheme = scheme(*b"cenc");
    let normal_tenc = encryption(1);
    let mut unknown_version = normal_scheme.clone();
    unknown_version[8] = 1;
    let mut unknown_flags = normal_tenc.clone();
    unknown_flags[11] = 1;
    let mut trailing = normal_tenc.clone();
    trailing[3] += 1;
    trailing.push(0);
    for (schm, tenc) in [
        (unknown_version, normal_tenc),
        (normal_scheme.clone(), unknown_flags),
        (normal_scheme, trailing),
    ] {
        let metadata = container(
            *b"sinf",
            &[atom(*b"frma", b"avc1"), schm, container(*b"schi", &[tenc])],
        );
        let bytes = movie(&sample_entry(&[metadata]), 1);
        assert_eq!(
            inspect_metadata(&bytes).unwrap().protection,
            Protection::Cenc
        );
        assert_eq!(
            inspect_drm_initialization(&bytes),
            Err(InspectionError("initialization-sample-protection-invalid"))
        );
    }
}

#[test]
fn diagnostic_protection_refuses_duplicate_evidence_before_choosing_a_value() {
    let entries = [
        sample_entry(&[sinf(), sinf()]),
        sample_entry(&[container(
            *b"sinf",
            &[
                atom(*b"frma", b"avc1"),
                atom(*b"frma", b"mp4a"),
                scheme(*b"cenc"),
                container(*b"schi", &[encryption(1)]),
            ],
        )]),
        sample_entry(&[container(
            *b"sinf",
            &[
                atom(*b"frma", b"avc1"),
                scheme(*b"cenc"),
                scheme(*b"cbcs"),
                container(*b"schi", &[encryption(1)]),
            ],
        )]),
        sample_entry(&[container(
            *b"sinf",
            &[
                atom(*b"frma", b"avc1"),
                scheme(*b"cenc"),
                container(*b"schi", &[encryption(1)]),
                container(*b"schi", &[encryption(2)]),
            ],
        )]),
        sample_entry(&[container(
            *b"sinf",
            &[
                atom(*b"frma", b"avc1"),
                scheme(*b"cenc"),
                container(*b"schi", &[encryption(1), encryption(2)]),
            ],
        )]),
    ];
    for entry in entries {
        let bytes = movie(&entry, 1);
        assert_eq!(
            inspect_metadata(&bytes).unwrap().protection,
            Protection::Cenc
        );
        assert_eq!(
            inspect_drm_initialization(&bytes),
            Err(InspectionError(
                "initialization-sample-protection-ambiguous"
            ))
        );
    }
}

#[test]
fn local_diagnostic_scans_only_top_level_metadata_in_the_inclusive_range() {
    let before = build_pssh_box(&WIDEVINE_SYSTEM_ID, b"opaque").unwrap();
    let moov = movie(&sample_entry(&[sinf()]), 1);
    let mut after = build_pssh_box(&PLAYREADY_SYSTEM_ID, b"opaque").unwrap();
    let retained = [before.as_slice(), &moov, &after].concat();
    after[..4].fill(0); // This box extends to the end of the selected range.
    let media = atom(*b"mdat", &[0; 3000]);
    let input = [
        b"prefix".as_slice(),
        &before,
        &media,
        &moov,
        &after,
        b"suffix",
    ]
    .concat();
    let first = 6;
    let last = input.len() as u64 - 7;
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&input).unwrap();
    let read = |mut budget, boxes| {
        let result = drm_initialization_bytes(
            file.try_clone().unwrap(),
            Some((first, last)),
            &mut budget,
            boxes,
        );
        (result, budget)
    };
    assert_eq!(read(retained.len() as u64, 4), (Ok(retained.clone()), 0));
    assert_eq!(
        read(retained.len() as u64 - 1, 4),
        (
            Err(InspectionError("mp4-metadata-size-limit")),
            after.len() as u64 - 1
        )
    );
    assert_eq!(
        read(retained.len() as u64, 3),
        (
            Err(InspectionError("mp4-box-count-limit")),
            after.len() as u64
        )
    );
    assert_eq!(
        movie_bytes(file, Some((first, last)), moov.len() as u64, 4).unwrap(),
        moov
    );
}

#[test]
fn local_diagnostic_charges_a_box_even_when_a_later_box_is_invalid() {
    let moov = movie(&sample_entry(&[sinf()]), 1);
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&moov).unwrap();
    file.write_all(&[0; 3]).unwrap();

    let mut remaining = moov.len() as u64;
    assert_eq!(
        drm_initialization_bytes(file, None, &mut remaining, 4),
        Err(InspectionError("invalid-mp4-box"))
    );
    assert_eq!(remaining, 0);

    let mut valid = tempfile::tempfile().unwrap();
    valid.write_all(&moov).unwrap();
    assert_eq!(
        drm_initialization_bytes(valid, None, &mut remaining, 4),
        Err(InspectionError("mp4-metadata-size-limit"))
    );
}

#[test]
fn local_diagnostic_enforces_the_per_initialization_limit_with_shared_budget_left() {
    let size = u32::try_from(MAX_METADATA_BYTES + 1).unwrap();
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&size.to_be_bytes()).unwrap();
    file.write_all(b"pssh").unwrap();
    file.set_len(u64::from(size)).unwrap();

    let mut remaining = 2 * MAX_METADATA_BYTES;
    assert_eq!(
        drm_initialization_bytes(file, None, &mut remaining, 4),
        Err(InspectionError("mp4-metadata-size-limit"))
    );
    assert_eq!(remaining, 2 * MAX_METADATA_BYTES);
}
