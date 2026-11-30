use super::{Range, RoleReferences};
use serde::Deserialize;

#[derive(Deserialize)]
struct Corpus {
    hls_ranges: Vec<RangeCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RangeCase {
    name: String,
    key: bool,
    media: Option<Vec<Option<Range>>>,
    initialization: Option<Range>,
    conflict: Option<String>,
}

#[test]
fn lean_conformance_hls_closed_ranges() {
    let corpus: Corpus = crate::lean_conformance::read("bounds");
    assert!(!corpus.hls_ranges.is_empty());
    let asset = [1; 32];
    let unrelated = [2; 32];
    for case in corpus.hls_ranges {
        let mut roles = RoleReferences::default();
        roles.segments.insert(unrelated, vec![None]);
        if let Some(ranges) = case.media {
            roles.segments.insert(asset, ranges);
        }
        if case.key {
            roles.keys.insert(asset);
        }
        assert_eq!(
            roles.initialization_conflict(&asset, case.initialization),
            case.conflict.as_deref(),
            "{}",
            case.name,
        );
    }
}
