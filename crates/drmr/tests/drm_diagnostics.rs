use std::path::Path;
use std::process::{Command, Output};

const KID: &str = "00010203-0405-0607-0809-0a0b0c0d0e0f";
const AUDIO_KID: &str = "30313233-3435-3637-3839-3a3b3c3d3e3f";
const WIDEVINE: &str = "edef8ba9-79d6-4ace-a3c8-27dcd51d21ed";

fn drmr(args: &[&str], input: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_drmr"))
        .env("PATH", "")
        .args(args)
        .arg(input)
        .output()
        .unwrap()
}

fn report(output: &Output) -> serde_json::Value {
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&output.stderr)))
}

fn dash(path: &Path, kid: &str) {
    std::fs::write(
        path,
        format!(
            r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" xmlns:cenc="urn:mpeg:cenc:2013" type="static">
    <Period><AdaptationSet contentType="video">
      <ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011" value="cenc" cenc:default_KID="{kid}"/>
      <SegmentTemplate initialization="init.mp4" media="segment-$Number$.m4s"/>
      <Representation id="private-representation-id" bandwidth="320000" codecs="avc1.64001f"/>
    </AdaptationSet></Period></MPD>"#
        ),
    )
    .unwrap();
}

#[test]
fn dash_checks_initialization_without_media_tools_or_segment_reads() {
    let root = drmr_core::native::private_tempdir().unwrap();
    let manifest = root.path().join("source.mpd");
    let init = root.path().join("init.mp4");
    std::fs::write(&init, include_bytes!("fixtures/bbb/cenc-iv8.mp4")).unwrap();
    dash(&manifest, KID);
    let output = drmr(&["verify", "--drm-only", "--json"], &manifest);
    let result = report(&output);
    assert!(output.status.success(), "{result}");
    assert_eq!(result["status"], "consistent");
    assert_eq!(result["tracks"][0]["initialization"]["key_ids"][0], KID);
    assert_eq!(result["media_verified"], false);
    assert_eq!(result["license_playback_verified"], false);
    assert!(!result.to_string().contains("private-representation-id"));

    dash(&manifest, "11111111-1111-1111-1111-111111111111");
    let output = drmr(&["verify", "--drm-only", "--json"], &manifest);
    assert_eq!(report(&output)["status"], "mismatch");
    assert_eq!(output.status.code(), Some(1));
    std::fs::remove_file(init).unwrap();
    let output = drmr(&["verify", "--drm-only", "--json"], &manifest);
    assert_eq!(report(&output)["status"], "incomplete");
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn dash_withholds_success_if_another_initialization_sample_entry_has_unknown_protection() {
    let root = drmr_core::native::private_tempdir().unwrap();
    let manifest = root.path().join("source.mpd");
    let mut bytes = include_bytes!("fixtures/bbb/cenc-iv8.mp4").to_vec();
    let audio_kid: [u8; 16] = std::array::from_fn(|index| 0x30 + u8::try_from(index).unwrap());
    let offset = bytes
        .windows(audio_kid.len())
        .position(|window| window == audio_kid)
        .unwrap();
    let box_type = &mut bytes[offset - 12..offset - 8];
    assert_eq!(box_type, b"tenc");
    box_type.copy_from_slice(b"free");
    std::fs::write(root.path().join("init.mp4"), bytes).unwrap();
    dash(&manifest, KID);
    let output = drmr(&["verify", "--drm-only", "--json"], &manifest);
    let result = report(&output);
    assert_eq!(output.status.code(), Some(1), "{result}");
    assert_eq!(result["status"], "incomplete");
    assert_eq!(
        result["tracks"][0]["findings"][0],
        "initialization-sample-protection-unconfirmed"
    );
}

#[test]
fn analyze_normalizes_an_explicit_playready_guid_file_without_tools() {
    let root = drmr_core::native::private_tempdir().unwrap();
    let input = root.path().join("kid.bin");
    std::fs::write(
        &input,
        [
            0x03, 0x02, 0x01, 0x00, 0x05, 0x04, 0x07, 0x06, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
            0x0e, 0x0f,
        ],
    )
    .unwrap();
    let output = drmr(
        &["analyze", "--drm-data", "kid-playready", "--json"],
        &input,
    );
    let result = report(&output);
    assert!(output.status.success(), "{result}");
    assert_eq!(result["key_ids"][0], KID);
}

fn expectation(
    format: &str,
    id: &str,
    role: &str,
    scheme: &str,
    default_kid: &str,
    declared_systems: &[&str],
) -> serde_json::Value {
    serde_json::json!({
        "schema_version": 1,
        "format": format,
        "tracks": [{
            "id": id,
            "kind": role,
            "scheme": scheme,
            "default_kid": default_kid,
            "declared_system_ids": declared_systems,
            "initialization_system_ids": []
        }]
    })
}

#[test]
fn ci_rejects_drift_and_accepts_an_explicit_expected_key_rotation() {
    let root = drmr_core::native::private_tempdir().unwrap();
    let asset = root.path().join("asset");
    std::fs::create_dir(&asset).unwrap();
    let manifest = asset.join("source.mpd");
    let initializer = asset.join("init.mp4");
    let mut bytes = include_bytes!("fixtures/bbb/cenc-iv8.mp4").to_vec();
    std::fs::write(&initializer, &bytes).unwrap();
    dash(&manifest, KID);
    let baseline = root.path().join("baseline.json");
    let output = drmr(
        &[
            "verify",
            "--drm-only",
            "--json",
            "--report-file",
            baseline.to_str().unwrap(),
        ],
        &manifest,
    );
    assert!(output.status.success());
    assert_eq!(std::fs::read(&baseline).unwrap(), output.stdout);

    let names = [
        "verify",
        "--drm-only",
        "--json",
        "--baseline",
        baseline.to_str().unwrap(),
    ];
    let same = drmr(&names, &manifest);
    assert!(same.status.success());
    assert_eq!(report(&same)["comparison"]["status"], "match");

    // Change the public KID in the initialization box. Media correspondence is outside this test.
    let raw_kid: [u8; 16] = std::array::from_fn(|index| u8::try_from(index).unwrap());
    let position = bytes
        .windows(raw_kid.len())
        .position(|window| window == raw_kid)
        .unwrap();
    bytes[position..position + raw_kid.len()].fill(0xa5);
    std::fs::write(&initializer, &bytes).unwrap();
    let new_kid = "a5a5a5a5-a5a5-a5a5-a5a5-a5a5a5a5a5a5";
    dash(&manifest, new_kid);
    let rotated = drmr(&names, &manifest);
    let changes = report(&rotated);
    assert_eq!(rotated.status.code(), Some(1));
    assert_eq!(changes["status"], "consistent");
    let fields: Vec<_> = changes["comparison"]["differences"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|change| change["field"].as_str())
        .collect();
    assert!(fields.contains(&"declared-key-ids"));
    assert!(fields.contains(&"initialization-key-ids"));

    let expect = root.path().join("expect.json");
    std::fs::write(
        &expect,
        expectation("dash", "dash-0000", "video", "cenc", new_kid, &[]).to_string(),
    )
    .unwrap();
    let names = [&names[..], &["--expect", expect.to_str().unwrap()]].concat();
    let allowed = drmr(&names, &manifest);
    assert!(allowed.status.success(), "{}", report(&allowed));
    assert_eq!(report(&allowed)["expectation"]["status"], "match");

    // A previous declaration restored without rotating the corresponding initializer is a mismatch.
    dash(&manifest, KID);
    let output = drmr(&names, &manifest);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(report(&output)["status"], "mismatch");
}

#[test]
fn hls_expectation_checks_default_kid_without_fabricating_a_declaration() {
    let root = drmr_core::native::private_tempdir().unwrap();
    let manifest = root.path().join("media.m3u8");
    std::fs::write(
        root.path().join("init.mp4"),
        include_bytes!("fixtures/bbb/cbcs-audio.mp4"),
    )
    .unwrap();
    // The role is inferred from a single initializer when CODECS is omitted.
    let master = root.path().join("master.m3u8");
    std::fs::write(
        &master,
        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100000\nmedia.m3u8\n",
    )
    .unwrap();
    std::fs::write(&manifest, format!(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:2\n#EXT-X-KEY:METHOD=SAMPLE-AES,KEYFORMAT=\"urn:uuid:{WIDEVINE}\",URI=\"https://license.example.invalid/private-license\"\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:2,\nmissing.m4s\n#EXT-X-ENDLIST\n"
    )).unwrap();
    let output = drmr(
        &["verify", "--drm-only", "--json", "--suggest-config"],
        &master,
    );
    let result = report(&output);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(result["status"], "incomplete");
    let id = result["tracks"][0]["id"].as_str().unwrap();
    assert_eq!(result["tracks"][0]["kind"], "audio");
    assert_eq!(result["tracks"][0]["key_id_check"], "unchecked");
    assert_eq!(result["configuration_guidance"]["status"], "available");
    assert!(!result.to_string().contains("private-license"));

    let path = root.path().join("expect.json");
    std::fs::write(
        &path,
        expectation("hls", id, "audio", "cbcs", AUDIO_KID, &[WIDEVINE]).to_string(),
    )
    .unwrap();
    let output = drmr(
        &[
            "verify",
            "--drm-only",
            "--json",
            "--expect",
            path.to_str().unwrap(),
        ],
        &master,
    );
    let result = report(&output);
    assert!(output.status.success(), "{result}");
    assert_eq!(result["expectation"]["status"], "match");
    assert_eq!(result["tracks"][0]["key_id_check"], "unchecked");
}

#[test]
fn explicit_hls_expectation_refuses_a_conflicting_or_invalid_declared_key_id() {
    let root = drmr_core::native::private_tempdir().unwrap();
    let manifest = root.path().join("media.m3u8");
    std::fs::write(
        root.path().join("init.mp4"),
        include_bytes!("fixtures/bbb/cbcs-audio.mp4"),
    )
    .unwrap();
    let expect = root.path().join("expect.json");
    std::fs::write(
        &expect,
        expectation("hls", "hls-init-1", "audio", "cbcs", AUDIO_KID, &[WIDEVINE]).to_string(),
    )
    .unwrap();
    let key = format!(
        r#"#EXT-X-KEY:METHOD=SAMPLE-AES,KEYFORMAT="urn:uuid:{WIDEVINE}",URI="key-not-requested""#
    );
    for (later, finding) in [
        (KID, "hls-key-id-conflict"),
        ("invalid", "hls-key-id-invalid"),
    ] {
        std::fs::write(&manifest, format!(
            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:2\n{key},KEYID={AUDIO_KID}\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:2,\nseg1.m4s\n{key},KEYID={later}\n#EXTINF:2,\nseg2.m4s\n#EXT-X-ENDLIST\n"
        )).unwrap();
        let output = drmr(
            &[
                "verify",
                "--drm-only",
                "--json",
                "--expect",
                expect.to_str().unwrap(),
            ],
            &manifest,
        );
        let result = report(&output);
        assert_eq!(output.status.code(), Some(1), "{result}");
        assert_eq!(result["status"], "incomplete");
        assert_eq!(
            result["tracks"][0]["findings"],
            serde_json::json!([finding])
        );
        assert_eq!(
            result["tracks"][0]["initialization"]["key_ids"][0],
            AUDIO_KID
        );
    }
}

#[test]
fn hls_does_not_select_one_track_from_a_muxed_initializer() {
    let root = drmr_core::native::private_tempdir().unwrap();
    let master = root.path().join("master.m3u8");
    let manifest = root.path().join("media.m3u8");
    std::fs::write(
        root.path().join("init.mp4"),
        include_bytes!("fixtures/bbb/cenc-iv8.mp4"),
    )
    .unwrap();
    std::fs::write(&master, "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=100000,CODECS=\"avc1.640015,mp4a.40.2\"\nmedia.m3u8\n").unwrap();
    std::fs::write(&manifest, format!(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:2\n#EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI=\"not-read\",KEYID={KID}\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:2,\nmissing.m4s\n#EXT-X-ENDLIST\n"
    )).unwrap();
    let output = drmr(&["verify", "--drm-only", "--json"], &master);
    let result = report(&output);
    assert_eq!(output.status.code(), Some(1), "{result}");
    assert_eq!(result["status"], "incomplete");
    assert_eq!(result["findings"][0], "hls-multiplexed-variant-unsupported");
}

#[test]
fn operator_playback_receipt_is_bound_to_the_inspected_metadata() {
    let root = drmr_core::native::private_tempdir().unwrap();
    let manifest = root.path().join("source.mpd");
    std::fs::write(
        root.path().join("init.mp4"),
        include_bytes!("fixtures/bbb/cenc-iv8.mp4"),
    )
    .unwrap();
    dash(&manifest, KID);
    let result = report(&drmr(&["verify", "--drm-only", "--json"], &manifest));
    let digest = result["metadata_sha256"].as_str().unwrap();
    let receipt_path = root.path().join("playback.json");
    let receipt = serde_json::json!({
        "schema_version": 1,
        "source": "operator-reported",
        "metadata_sha256": digest,
        "key_system": "org.w3.clearkey",
        "outcome": "played"
    });
    std::fs::write(&receipt_path, receipt.to_string()).unwrap();
    let args = [
        "verify",
        "--drm-only",
        "--json",
        "--playback-receipt",
        receipt_path.to_str().unwrap(),
    ];
    let output = drmr(&args, &manifest);
    let result = report(&output);
    assert!(output.status.success());
    assert_eq!(result["operator_playback"], receipt);
    assert_eq!(result["license_playback_verified"], false);
    assert_eq!(result["media_verified"], false);

    dash(&manifest, "11111111-1111-1111-1111-111111111111");
    let output = drmr(&args, &manifest);
    assert_eq!(output.status.code(), Some(2));
    assert!(report(&output).get("operator_playback").is_none());
}

#[cfg(unix)]
#[test]
fn local_diagnostics_refuse_initialization_paths_outside_the_manifest_root() {
    let root = drmr_core::native::private_tempdir().unwrap();
    let asset = root.path().join("asset");
    std::fs::create_dir(&asset).unwrap();
    let manifest = asset.join("source.mpd");
    let outside = root.path().join("outside.mp4");
    std::fs::write(&outside, include_bytes!("fixtures/bbb/cenc-iv8.mp4")).unwrap();
    dash(&manifest, KID);
    std::os::unix::fs::symlink(outside, asset.join("init.mp4")).unwrap();
    let output = drmr(&["verify", "--drm-only", "--json"], &manifest);
    let result = report(&output);
    assert_eq!(output.status.code(), Some(1));
    assert!(result["tracks"][0]["initialization"].is_null());
    assert!(result["metadata_sha256"].is_null());

    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, text.replace("init.mp4", "../outside.mp4")).unwrap();
    let output = drmr(&["verify", "--drm-only", "--json"], &manifest);
    assert_eq!(output.status.code(), Some(1));
    assert!(report(&output)["tracks"][0]["initialization"].is_null());
}

#[cfg(unix)]
#[test]
fn local_diagnostics_do_not_replace_invalid_utf8_in_a_reference() {
    let root = drmr_core::native::private_tempdir().unwrap();
    let manifest = root.path().join("source.mpd");
    std::fs::write(
        root.path().join("init\u{fffd}.mp4"),
        include_bytes!("fixtures/bbb/cenc-iv8.mp4"),
    )
    .unwrap();
    dash(&manifest, KID);
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, text.replace("init.mp4", "init%FF.mp4")).unwrap();
    let output = drmr(&["verify", "--drm-only", "--json"], &manifest);
    assert_eq!(output.status.code(), Some(1));
    let result = report(&output);
    assert!(result["tracks"][0]["initialization"].is_null());
    assert_eq!(
        result["tracks"][0]["findings"][0],
        "invalid-diagnostic-reference"
    );
}
