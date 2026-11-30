use super::*;
use crate::playready::{build_playready_v43, build_pro, build_pssh_box, kid_uuid_to_playready_b64};

const KID: &str = "00010203-0405-0607-0809-0a0b0c0d0e0f";
const GUID: &str = "AwIBAAUEBwYICQoLDA0ODw==";
const COMMON_SYSTEM: &str = "1077efec-c0b2-4d02-ace3-3c1e52e2fb4b";
const PLAYREADY_SYSTEM: &str = "9a04f079-9840-4286-ab92-e65be0885f95";
const URL: &str = "https://license.example.invalid/path?secret=sentinel";
const PSSH: &str = concat!(
    "000000347073736801000000",
    "1077efecc0b24d02ace33c1e52e2fb4b",
    "00000001",
    "000102030405060708090a0b0c0d0e0f",
    "00000000",
);

#[test]
fn version_one_pssh_reports_the_explicit_kid_list() {
    let report = inspect(DrmDataKind::Pssh, DrmDataEncoding::Hex, PSSH.as_bytes()).unwrap();
    assert_eq!(report.system_id.as_deref(), Some(COMMON_SYSTEM));
    assert_eq!(report.pssh_version, Some(1));
    assert_eq!(report.key_ids, [KID]);
    assert_eq!(report.key_id_evidence, DrmKeyIdEvidence::Observed);
    assert_eq!(
        serde_json::to_value(&report).unwrap(),
        serde_json::json!({
            "schema_version": 1,
            "format": "pssh",
            "system_id": COMMON_SYSTEM,
            "pssh_version": 1,
            "key_ids": [KID],
            "key_id_evidence": "observed"
        })
    );
}

#[test]
fn version_zero_pssh_does_not_disclose_or_interpret_opaque_data() {
    let bytes = build_pssh_box(&[0; 16], URL.as_bytes()).unwrap();
    let report = inspect(DrmDataKind::Pssh, DrmDataEncoding::Binary, &bytes).unwrap();
    assert_eq!(report.pssh_version, Some(0));
    assert_eq!(report.key_ids, Vec::<String>::new());
    assert_eq!(report.key_id_evidence, DrmKeyIdEvidence::NotObserved);
    assert!(!serde_json::to_string(&report).unwrap().contains("sentinel"));
    assert!(!format!("{report:?}").contains("sentinel"));
}

#[test]
fn pssh_rejects_partial_boxes_unsupported_versions_and_inexact_payloads() {
    let bytes = hex::decode(PSSH).unwrap();
    let mut excess = bytes.clone();
    excess[3] += 1;
    excess.push(0);
    let mut other_version = bytes.clone();
    other_version[8] = 2;
    let mut flags = bytes.clone();
    flags[11] = 1;
    let mut huge_count = bytes.clone();
    huge_count[28..32].copy_from_slice(&u32::MAX.to_be_bytes());
    let mut huge_data = bytes.clone();
    huge_data[48..52].copy_from_slice(&u32::MAX.to_be_bytes());
    let mut nested = bytes.clone();
    nested[4..8].copy_from_slice(b"moov");
    for invalid in [
        Vec::new(),
        bytes[..51].to_vec(),
        [bytes.as_slice(), &[0]].concat(),
        [bytes.as_slice(), bytes.as_slice()].concat(),
        excess,
        other_version,
        flags,
        huge_count,
        huge_data,
        nested,
    ] {
        assert_eq!(
            inspect(DrmDataKind::Pssh, DrmDataEncoding::Binary, &invalid),
            Err(InspectionError("pssh-invalid"))
        );
    }
}

#[test]
fn playready_pro_reports_the_header_and_only_normalized_kids() {
    let media = build_playready_v43(KID, URL).unwrap();
    let encoded = format!("  {}\r\n", media.pro_b64);
    let report = inspect(
        DrmDataKind::PlayreadyPro,
        DrmDataEncoding::Base64,
        encoded.as_bytes(),
    )
    .unwrap();
    assert_eq!(report.system_id.as_deref(), Some(PLAYREADY_SYSTEM));
    assert_eq!(
        report.playready_header_version,
        Some(PlayreadyHeaderVersion::V43)
    );
    assert_eq!(report.key_ids, [KID]);
    assert_eq!(report.key_id_evidence, DrmKeyIdEvidence::Observed);
    let json = serde_json::to_string(&report).unwrap();
    let debug = format!("{report:?}");
    for value in [URL, "sentinel", "<WRMHEADER", GUID, &media.pro_b64] {
        assert!(!json.contains(value));
        assert!(!debug.contains(value));
    }
}

#[test]
fn playready_pro_uses_each_versions_kid_location() {
    let v40 = format!("<KID>{GUID}</KID>");
    let v41 = format!(r#"<PROTECTINFO><KID VALUE="{GUID}"></KID></PROTECTINFO>"#);
    let v42 = format!("<PROTECTINFO><KIDS><KID VALUE=\"{GUID}\"></KID></KIDS></PROTECTINFO>");
    for (version, data) in [
        (PlayreadyHeaderVersion::V40, &v40),
        (PlayreadyHeaderVersion::V41, &v41),
        (PlayreadyHeaderVersion::V42, &v42),
        (PlayreadyHeaderVersion::V43, &v42),
    ] {
        let xml = format!(
            r#"<WRMHEADER xmlns="{WRMHEADER_NS}" version="{}"><DATA>{data}</DATA></WRMHEADER>"#,
            version.as_str()
        );
        let pro = build_pro(xml.as_str()).unwrap();
        let report = inspect(DrmDataKind::PlayreadyPro, DrmDataEncoding::Binary, &pro).unwrap();
        assert_eq!(report.playready_header_version, Some(version));
        assert_eq!(report.key_ids, [KID]);
    }
}

#[test]
fn playready_pro_does_not_treat_custom_elements_as_kids() {
    let xml = format!(
        r#"<WRMHEADER xmlns="{WRMHEADER_NS}" version="4.3.0.0"><DATA><PROTECTINFO></PROTECTINFO><CUSTOMATTRIBUTES><KIDS><KID VALUE="{GUID}"></KID></KIDS></CUSTOMATTRIBUTES></DATA></WRMHEADER>"#
    );
    let pro = build_pro(xml.as_str()).unwrap();
    let report = inspect(DrmDataKind::PlayreadyPro, DrmDataEncoding::Binary, &pro).unwrap();
    assert_eq!(report.key_ids, Vec::<String>::new());
    assert_eq!(report.key_id_evidence, DrmKeyIdEvidence::NotObserved);
}

#[test]
fn malformed_pro_returns_a_fixed_error() {
    let media = build_playready_v43(KID, URL).unwrap();
    let mut trailing = media.pro_bytes.clone();
    trailing.extend([0, 0]);
    let mut extra_record = media.pro_bytes.clone();
    extra_record[4] = 2;
    let wrong_root = build_pro("<Other version=\"4.3.0.0\"></Other>").unwrap();
    let invalid = media.wrmheader_xml.replace(GUID, URL);
    let invalid_kid = build_pro(invalid.as_str()).unwrap();
    for pro in [trailing, extra_record, wrong_root, invalid_kid] {
        assert_eq!(
            inspect(DrmDataKind::PlayreadyPro, DrmDataEncoding::Binary, &pro),
            Err(InspectionError("playready-pro-invalid"))
        );
    }
}

#[test]
fn kid_formats_normalize_to_the_same_uuid() {
    let formatted = format!("{}\r\n", KID.to_ascii_uppercase());
    let uuid = inspect(
        DrmDataKind::KidUuid,
        DrmDataEncoding::Text,
        formatted.as_bytes(),
    )
    .unwrap();
    let playready = inspect(
        DrmDataKind::KidPlayready,
        DrmDataEncoding::Base64,
        GUID.as_bytes(),
    )
    .unwrap();
    assert_eq!(uuid.key_ids, [KID]);
    assert_eq!(playready.key_ids, uuid.key_ids);
    assert_eq!(playready.key_id_evidence, DrmKeyIdEvidence::Observed);
    assert_eq!(
        kid_uuid_to_playready_b64(uuid.key_ids[0].as_str()).unwrap(),
        GUID
    );
    let bytes = STANDARD.decode(GUID).unwrap();
    assert_eq!(
        inspect(DrmDataKind::KidPlayready, DrmDataEncoding::Binary, &bytes).unwrap(),
        playready
    );
    assert_eq!(
        inspect(
            DrmDataKind::KidUuid,
            DrmDataEncoding::Text,
            b"000102030-405-0607-0809-0a0b0c0d0e0f"
        ),
        Err(InspectionError("kid-invalid"))
    );
    assert_eq!(
        inspect(
            DrmDataKind::KidPlayready,
            DrmDataEncoding::Base64,
            GUID.trim_end_matches('=').as_bytes()
        ),
        Err(InspectionError("drm-data-encoding-invalid"))
    );
}

#[test]
fn encoded_and_decoded_inputs_have_independent_bounds() {
    let raw = vec![0; MAX_DRM_DATA_BYTES + 1];
    let encoded = STANDARD.encode(&raw);
    let oversized = vec![b' '; MAX_DRM_DATA_INPUT_BYTES + 1];
    for (encoding, data) in [
        (DrmDataEncoding::Binary, raw.as_slice()),
        (DrmDataEncoding::Base64, encoded.as_bytes()),
        (DrmDataEncoding::Hex, oversized.as_slice()),
    ] {
        assert_eq!(
            inspect(DrmDataKind::Pssh, encoding, data),
            Err(InspectionError("drm-data-size-limit"))
        );
    }
    assert_eq!(
        inspect(DrmDataKind::Pssh, DrmDataEncoding::Base64, URL.as_bytes()),
        Err(InspectionError("drm-data-encoding-invalid"))
    );
    let pssh = build_pssh_box(&[0; 16], &vec![0; MAX_DRM_DATA_BYTES - 32]).unwrap();
    let hex = format!("{}\r\n", hex::encode(pssh));
    assert_eq!(hex.len(), MAX_DRM_DATA_INPUT_BYTES);
    assert!(inspect(DrmDataKind::Pssh, DrmDataEncoding::Hex, hex.as_bytes()).is_ok());
}
