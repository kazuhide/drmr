use super::super::reader::{Location, Reader};
use super::{Playlist, Target, parse_with_reference_ids};
use crate::inspection::{Protection, TrackKind};

const KID: &str = "00112233-4455-6677-8899-aabbccddeeff";
const OTHER_KID: &str = "11223344-5566-7788-99aa-bbccddeeff00";
const FAIRPLAY: &str = "94ce86fb-07ff-4f43-adb8-93d2fa968ca2";
const PLAYREADY: &str = "9a04f079-9840-4286-ab92-e65be0885f95";
const WIDEVINE: &str = "edef8ba9-79d6-4ace-a3c8-27dcd51d21ed";

fn parse(bytes: &[u8]) -> Result<Playlist, &'static str> {
    let playlist = Location::Remote("https://example.invalid/catalog/source.m3u8".into());
    parse_with_reference_ids(bytes, |path| Reader::reference_id(&playlist, &[], path))
}

fn targets(playlist: &str) -> Vec<Target> {
    let Playlist::Media(targets, _) = parse(playlist.as_bytes()).unwrap() else {
        panic!("expected a media playlist");
    };
    targets
}

#[test]
fn derives_clear_initialization_and_retains_its_line() {
    let media = targets(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:2\n\n\
         #EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:2,\nseg.m4s\n#EXT-X-ENDLIST\n",
    );
    let [target] = media.as_slice() else {
        panic!("expected one target")
    };
    assert_eq!(target.label, "hls-init-1");
    assert_eq!(target.line, 5);
    assert_eq!(target.scheme, Some(Protection::Clear));
    assert_eq!(target.kids, Vec::<String>::new());
    assert_eq!(target.drms, Vec::<String>::new());
    assert_eq!(target.init.as_ref().unwrap().path, "init.mp4");
    assert_eq!(target.init.as_ref().unwrap().range, None);
    assert_eq!(target.reason, None);
}

#[test]
fn associates_scoped_provider_formats_and_explicit_kid() {
    let media = targets(
        "#EXTM3U\n#EXT-X-TARGETDURATION:2\n\
         #EXT-X-KEY:METHOD=SAMPLE-AES,KEYFORMAT=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\",URI=\"data:text/plain;base64,opaque\",KEYID=0x00112233445566778899AABBCCDDEEFF\n\
         #EXT-X-KEY:METHOD=SAMPLE-AES,KEYFORMAT=\"com.microsoft.playready\",URI=\"data:text/plain;base64,opaque\"\n\
         #EXT-X-KEY:METHOD=SAMPLE-AES,KEYFORMAT=\"com.apple.streamingkeydelivery\",URI=\"skd://private\"\n\
         #EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:2,\nseg.m4s\n#EXT-X-ENDLIST\n",
    );
    let [target] = media.as_slice() else {
        panic!("expected one target")
    };
    assert_eq!(target.scheme, Some(Protection::Cbcs));
    assert_eq!(target.kids, [KID]);
    assert_eq!(target.drms, [FAIRPLAY, PLAYREADY, WIDEVINE]);
    assert_eq!(target.reason, None);
}

#[test]
fn accepts_disjoint_explicit_initialization_range_for_ctr() {
    let media = targets(
        "#EXTM3U\n#EXT-X-TARGETDURATION:2\n\
         #EXT-X-MAP:URI=\"media.mp4?auth=private\",BYTERANGE=\"40@9\"\n\
         #EXT-X-KEY:METHOD=SAMPLE-AES-CTR,KEYFORMAT=\"com.microsoft.playready\",URI=\"data:text/plain;base64,opaque\"\n\n\
         #EXTINF:2,\n#EXT-X-BYTERANGE:80@49\n./media.mp4?auth=private\n#EXT-X-ENDLIST\n",
    );
    let [target] = media.as_slice() else {
        panic!("expected one target")
    };
    assert_eq!(target.scheme, Some(Protection::Cenc));
    assert_eq!(target.kids, Vec::<String>::new());
    assert_eq!(target.drms, [PLAYREADY]);
    assert_eq!(target.init.as_ref().unwrap().range, Some((9, 48)));
    assert_eq!(target.init.as_ref().unwrap().bases, Vec::<String>::new());
}

#[test]
fn discovers_multivariant_video_and_audio_without_key_references() {
    let playlist = b"#EXTM3U\n\
        #EXT-X-SESSION-KEY:METHOD=SAMPLE-AES,URI=\"https://key.invalid/hidden\"\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio\",NAME=\"Main\",URI=\"audio.m3u8?token=private\"\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"embedded\",NAME=\"Main\"\n\
        #EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=640x360,AUDIO=\"audio\"\n\
        video.m3u8?token=private\n\
        #EXT-X-STREAM-INF:BANDWIDTH=64000,CODECS=\"mp4a.40.2\"\n\
        radio.m3u8?token=private\n";
    let Playlist::Master(references, _) = parse(playlist).unwrap() else {
        panic!("expected a multivariant playlist");
    };
    let [audio, video, radio] = references.as_slice() else {
        panic!("expected three references")
    };
    assert!(audio.path == "audio.m3u8?token=private" && audio.line == 3);
    assert_eq!(audio.kind, TrackKind::Audio);
    assert!(video.path == "video.m3u8?token=private" && video.line == 6);
    assert_eq!(video.kind, TrackKind::Video);
    assert_eq!(radio.kind, TrackKind::Audio);
}

#[test]
fn infers_variant_kind_only_from_positive_evidence() {
    let playlist = b"#EXTM3U\n\
        #EXT-X-STREAM-INF:BANDWIDTH=64000\nradio.m3u8\n\
        #EXT-X-STREAM-INF:BANDWIDTH=700000,CODECS=\"hvc1.1.6.L93.B0\"\nvideo.m3u8\n\
        #EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=0x360\nother.m3u8\n";
    let Playlist::Master(references, _) = parse(playlist).unwrap() else {
        panic!("expected a multivariant playlist");
    };
    assert_eq!(
        references
            .iter()
            .map(|reference| reference.kind)
            .collect::<Vec<_>>(),
        [TrackKind::Unknown, TrackKind::Video, TrackKind::Unknown],
    );
}

#[test]
fn accepts_mixed_codecs_with_an_external_alternate_rendition_group() {
    for (attribute, primary_kind, alternate_kind) in [
        ("AUDIO", TrackKind::Video, TrackKind::Audio),
        ("VIDEO", TrackKind::Audio, TrackKind::Video),
    ] {
        let playlist = format!(
            "#EXTM3U\n\
             #EXT-X-STREAM-INF:BANDWIDTH=900000,CODECS=\"avc1.64001f,mp4a.40.2\",{attribute}=\"selected\"\nprimary.m3u8\n\
             #EXT-X-MEDIA:TYPE={attribute},GROUP-ID=\"other\",NAME=\"Inline\"\n\
             #EXT-X-MEDIA:TYPE={attribute},GROUP-ID=\"selected\",NAME=\"One\",URI=\"one.m3u8\"\n\
             #EXT-X-MEDIA:TYPE={attribute},GROUP-ID=\"selected\",NAME=\"Two\",URI=\"sub/two.m3u8\"\n"
        );
        let Playlist::Master(references, _) = parse(playlist.as_bytes()).unwrap() else {
            panic!("expected a multivariant playlist");
        };
        assert_eq!(
            references
                .iter()
                .map(|reference| reference.kind)
                .collect::<Vec<_>>(),
            [primary_kind, alternate_kind, alternate_kind],
        );
    }
}

#[test]
fn resolution_and_inline_audio_require_distinct_role_owners_without_codecs() {
    let playlist = b"#EXTM3U\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio\",NAME=\"Inline\"\n\
        #EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=640x360,AUDIO=\"audio\"\n\
        primary.m3u8\n";
    assert!(matches!(
        parse(playlist),
        Err("hls-multiplexed-variant-unsupported")
    ));
}

#[test]
fn uri_less_renditions_establish_the_primary_kind_without_codec_hints() {
    for (media, kind) in [("AUDIO", TrackKind::Audio), ("VIDEO", TrackKind::Video)] {
        let playlist = format!(
            "#EXTM3U\n\
             #EXT-X-STREAM-INF:BANDWIDTH=64000,{media}=\"selected\"\nprimary.m3u8\n\
             #EXT-X-MEDIA:TYPE={media},GROUP-ID=\"selected\",NAME=\"Main\"\n"
        );
        let Playlist::Master(references, _) = parse(playlist.as_bytes()).unwrap() else {
            panic!("expected a multivariant playlist");
        };
        assert_eq!(references[0].kind, kind);
    }
}

#[test]
fn an_external_rendition_does_not_make_the_primary_carry_its_kind() {
    let playlist = b"#EXTM3U\n\
        #EXT-X-STREAM-INF:BANDWIDTH=64000,AUDIO=\"selected\"\npack%2Fmain.m3u8\n\
        #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"selected\",NAME=\"Main\",URI=\"pack/main.m3u8\"\n";
    let Playlist::Master(references, _) = parse(playlist).unwrap() else {
        panic!("expected a multivariant playlist");
    };
    let [primary, alternate] = references.as_slice() else {
        panic!("expected two references");
    };
    assert_eq!(primary.identity, alternate.identity);
    assert_eq!(primary.kind, TrackKind::Unknown);
    assert_eq!(alternate.kind, TrackKind::Audio);
}

#[test]
fn refuses_mixed_codecs_without_a_separate_owner_for_one_role() {
    for (name, group, renditions) in [
        ("no group", "", ""),
        (
            "another group",
            ",AUDIO=\"selected\"",
            "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"other\",NAME=\"Other\",URI=\"audio.m3u8\"\n",
        ),
        (
            "aliases the primary URL",
            ",AUDIO=\"selected\"",
            "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"selected\",NAME=\"Same\",URI=\"sub/../primary.m3u8\"\n",
        ),
        (
            "includes an inline rendition",
            ",AUDIO=\"selected\"",
            "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"selected\",NAME=\"Inline\"\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"selected\",NAME=\"External\",URI=\"audio.m3u8\"\n",
        ),
        (
            "unresolvable reference",
            ",VIDEO=\"selected\"",
            "#EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID=\"selected\",NAME=\"Unresolved\",URI=\"file:///unresolved.m3u8\"\n",
        ),
    ] {
        let playlist = format!(
            "#EXTM3U\n{renditions}\
             #EXT-X-STREAM-INF:BANDWIDTH=900000,CODECS=\"avc1.64001f,mp4a.40.2\"{group}\nprimary.m3u8\n"
        );
        assert_eq!(
            parse(playlist.as_bytes()).err(),
            Some("hls-multiplexed-variant-unsupported"),
            "{name}",
        );
    }
}

#[test]
fn refuses_variable_dependent_playlists_before_identifying_any_reference() {
    for body in [
        "#EXT-X-STREAM-INF:BANDWIDTH=1\n{$asset}.m3u8\n",
        "#EXT-X-STREAM-INF:BANDWIDTH=1,AUDIO=\"{$asset}\"\nprimary.m3u8\n",
        "#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=1,URI=\"{$asset}.m3u8\"\n",
        "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio\",NAME=\"Main\",URI=\"{$asset}.m3u8\"\n",
        "#EXT-X-STREAM-INF:BANDWIDTH=1\nprimary.m3u8\n\
         #EXT-X-SESSION-KEY:METHOD=SAMPLE-AES,URI=\"{$asset}.m3u8\"\n",
        "#EXT-X-MAP:URI=\"init.mp4\"\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"{$asset}.mp4\"\n\
         #EXTINF:2,\nseg.m4s\n#EXT-X-ENDLIST\n",
        "#EXT-X-MAP:URI=\"{$asset}.mp4\"\n#EXTINF:2,\nseg.m4s\n#EXT-X-ENDLIST\n",
        "#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:2,\n{$asset}.m4s\n#EXT-X-ENDLIST\n",
    ] {
        let playlist = format!("#EXTM3U\n#EXT-X-DEFINE:NAME=\"asset\",VALUE=\"name\"\n{body}");
        let identified = std::cell::Cell::new(false);
        let result = parse_with_reference_ids(playlist.as_bytes(), |_| {
            identified.set(true);
            None
        });
        assert!(matches!(
            result,
            Err("hls-variable-substitution-unsupported")
        ));
        assert!(!identified.get());
    }
}

#[test]
fn permits_variable_syntax_in_uninterpreted_titles_and_comments() {
    let media = targets(
        "#EXTM3U\n#EXT-X-DEFINE:NAME=\"asset\",VALUE=\"unused\"\n\
         # description {$asset}\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:2,Title {$asset}\n\
         seg.m4s\n#EXT-X-ENDLIST\n",
    );
    assert!(media[0].init.is_some());
    assert_eq!(media[0].reason, None);
}

#[test]
fn refuses_a_child_with_the_same_identity_as_a_session_key() {
    let playlist = b"#EXTM3U\n\
        #EXT-X-STREAM-INF:BANDWIDTH=64000\n./radio.m3u8\n\
        #EXT-X-SESSION-KEY:METHOD=SAMPLE-AES,URI=\"keys/../radio.m3u8\"\n";
    assert!(matches!(
        parse(playlist),
        Err("hls-playlist-reuses-key-uri")
    ));
}

#[test]
fn leaves_default_unknown_for_rotating_keys_on_the_same_initialization() {
    let media = targets(&format!(
        "#EXTM3U\n#EXT-X-TARGETDURATION:2\n\
         #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"key1\",KEYID={KID}\n\
         #EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:2,\nfirst.m4s\n\
         #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"key2\",KEYID={OTHER_KID}\n\
         #EXTINF:2,\nsecond.m4s\n#EXT-X-ENDLIST\n",
    ));
    let [target] = media.as_slice() else {
        panic!("expected one target")
    };
    assert_eq!(target.scheme, Some(Protection::Cbcs));
    assert_eq!(target.kids, Vec::<String>::new());
    assert!(target.init.is_some());
    assert_eq!(target.reason, Some("hls-key-id-conflict"));
}

#[test]
fn ignores_repeated_map_without_any_following_segments() {
    let media = targets(&format!(
        "#EXTM3U\n#EXT-X-TARGETDURATION:2\n\
         #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"key1\",KEYID={KID}\n\
         #EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:2,\nfirst.m4s\n\
         #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"key2\",KEYID={OTHER_KID}\n\
         #EXT-X-MAP:URI=\"init.mp4\"\n#EXT-X-ENDLIST\n",
    ));
    let [target] = media.as_slice() else {
        panic!("expected one target");
    };
    assert_eq!(target.kids, [KID]);
    assert!(target.init.is_some());
}

#[test]
fn leaves_kid_unresolved_when_it_changes_between_map_and_first_segment() {
    let media = targets(&format!(
        "#EXTM3U\n#EXT-X-TARGETDURATION:2\n\
         #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"key1\",KEYID={KID}\n\
         #EXT-X-MAP:URI=\"init.mp4\"\n\
         #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"key2\",KEYID={OTHER_KID}\n\
         #EXTINF:2,\nfirst.m4s\n#EXT-X-ENDLIST\n",
    ));
    let [target] = media.as_slice() else {
        panic!("expected one target");
    };
    assert_eq!(target.scheme, Some(Protection::Cbcs));
    assert_eq!(target.kids, Vec::<String>::new());
    assert_eq!(target.reason, Some("hls-key-id-conflict"));
}

#[test]
fn preserves_kid_conflict_across_missing_declarations_and_aliased_maps() {
    let media = targets(&format!(
        "#EXTM3U\n#EXT-X-TARGETDURATION:2\n\
         #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"key1\",KEYID={KID}\n\
         #EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:2,\nfirst.m4s\n\
         #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"key2\"\n#EXTINF:2,\nsecond.m4s\n\
         #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"key3\",KEYID={OTHER_KID}\n\
         #EXT-X-MAP:URI=\"pack/../init.mp4\"\n#EXTINF:2,\nthird.m4s\n#EXT-X-ENDLIST\n",
    ));
    let [target] = media.as_slice() else {
        panic!("expected one target");
    };
    assert_eq!(target.scheme, Some(Protection::Cbcs));
    assert_eq!(target.kids, Vec::<String>::new());
    assert_eq!(target.reason, Some("hls-key-id-conflict"));
    assert!(target.init.is_some());
}

#[test]
fn reports_malformed_and_conflicting_format_kids_without_discarding_init() {
    for (kid, reason) in [
        ("malformed", "hls-key-id-invalid"),
        (OTHER_KID, "hls-key-id-conflict"),
    ] {
        let media = targets(&format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:2\n\
             #EXT-X-KEY:METHOD=SAMPLE-AES,KEYFORMAT=\"com.microsoft.playready\",URI=\"data:text/plain;base64,opaque\",KEYID={KID}\n\
             #EXT-X-KEY:METHOD=SAMPLE-AES,KEYFORMAT=\"com.apple.streamingkeydelivery\",URI=\"skd://private\",KEYID={kid}\n\
             #EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:2,\nfirst.m4s\n#EXT-X-ENDLIST\n",
        ));
        let [target] = media.as_slice() else {
            panic!("expected one target");
        };
        assert_eq!(target.scheme, Some(Protection::Cbcs));
        assert_eq!(target.kids, Vec::<String>::new());
        assert_eq!(target.reason, Some(reason));
        assert!(target.init.is_some());
    }
}

#[test]
fn reports_a_kid_declared_only_after_the_map_as_unresolved() {
    let media = targets(&format!(
        "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MAP:URI=\"init.mp4\"\n\
         #EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"key1\",KEYID={KID}\n\
         #EXTINF:2,\nfirst.m4s\n#EXT-X-ENDLIST\n",
    ));
    let [target] = media.as_slice() else {
        panic!("expected one target");
    };
    assert_eq!(target.kids, Vec::<String>::new());
    assert_eq!(target.reason, Some("hls-default-kid-unresolved"));
    assert!(target.init.is_some());
}

#[test]
fn reset_and_distinct_initialization_keep_declarations_separate() {
    let media = targets(&format!(
        "#EXTM3U\n#EXT-X-TARGETDURATION:2\n\
         #EXT-X-KEY:METHOD=SAMPLE-AES,KEYFORMAT=\"com.apple.streamingkeydelivery\",URI=\"skd://first\",KEYID={KID}\n\
         #EXT-X-MAP:URI=\"one.mp4\"\n#EXTINF:2,\nfirst.m4s\n\
         #EXT-X-KEY:METHOD=NONE\n#EXT-X-MAP:URI=\"clear.mp4\"\n#EXTINF:2,\nsecond.m4s\n\
         #EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI=\"third-key\",KEYID={OTHER_KID}\n\
         #EXT-X-MAP:URI=\"three.mp4\"\n#EXTINF:2,\nthird.m4s\n#EXT-X-ENDLIST\n",
    ));
    let [cbcs, clear, cenc] = media.as_slice() else {
        panic!("expected three targets")
    };
    assert_eq!(cbcs.scheme, Some(Protection::Cbcs));
    assert_eq!(cbcs.kids, [KID]);
    assert_eq!(clear.scheme, Some(Protection::Clear));
    assert!(clear.kids.is_empty() && clear.drms.is_empty());
    assert_eq!(cenc.scheme, Some(Protection::Cenc));
    assert_eq!(cenc.kids, [OTHER_KID]);
    assert_eq!(cenc.drms, Vec::<String>::new());
}

#[test]
fn rejects_unbounded_or_ambiguous_initialization_resources() {
    for (map, segment_range) in [
        (",BYTERANGE=\"40\"", "#EXT-X-BYTERANGE:40@40\n"),
        (
            ",BYTERANGE=\"40@18446744073709551615\"",
            "#EXT-X-BYTERANGE:40@40\n",
        ),
        (",BYTERANGE=\"40@0\"", "#EXT-X-BYTERANGE:40@39\n"),
        ("", "#EXT-X-BYTERANGE:40@40\n"),
    ] {
        let media = targets(&format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MAP:URI=\"shared.mp4\"{map}\n\
             #EXTINF:2,\n{segment_range}pack/../shared.mp4\n#EXT-X-ENDLIST\n",
        ));
        let [target] = media.as_slice() else {
            panic!("expected one target")
        };
        assert!(target.init.is_none() && target.reason.is_some());
    }
}

#[test]
fn leaves_whole_resource_encryption_and_reused_key_uris_unchecked() {
    for (method, key_uri, reason) in [
        (
            "AES-128",
            "key.bin",
            "hls-whole-resource-encryption-unsupported",
        ),
        (
            "SAMPLE-AES",
            "keys/../init.mp4?token=private",
            "hls-init-reuses-key-uri",
        ),
    ] {
        let media = targets(&format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:2\n\
             #EXT-X-KEY:METHOD={method},URI=\"{key_uri}\"\n\
             #EXT-X-MAP:URI=\"init.mp4?token=private\"\n\
             #EXTINF:2,\nseg.m4s\n#EXT-X-ENDLIST\n",
        ));
        let [target] = media.as_slice() else {
            panic!("expected one target");
        };
        assert_eq!(target.reason, Some(reason));
        assert!(target.init.is_none());
    }
}

#[test]
fn reports_missing_map_and_refuses_live_or_mixed_playlists() {
    let media = targets("#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\nseg.ts\n#EXT-X-ENDLIST\n");
    let [target] = media.as_slice() else {
        panic!("expected one target")
    };
    assert_eq!(target.reason, Some("hls-init-map-missing"));
    assert!(target.init.is_none());
    assert!(matches!(
        parse(b"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\nseg.m4s\n"),
        Err("hls-live-playlist-unsupported")
    ));
    assert!(matches!(
        parse(b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\nvideo.m3u8\n#EXT-X-MAP:URI=\"init.mp4\"\n"),
        Err("hls-ambiguous-playlist")
    ));
}
