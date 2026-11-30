use super::drm_initialization_bytes;
use serde::Deserialize;
use std::io::Write as _;

#[derive(Deserialize)]
struct Corpus {
    initialization_budget: Vec<BudgetCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BudgetCase {
    name: String,
    initial: u64,
    calls: Vec<BudgetCall>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BudgetCall {
    boxes: Vec<FixtureBox>,
    remaining: u64,
    outcome: String,
    retained: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureBox {
    kind: BoxKind,
    size: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum BoxKind {
    Movie,
    Protection,
    Media,
    Invalid,
}

#[test]
fn lean_conformance_initialization_budget_is_cumulative() {
    let corpus: Corpus = crate::lean_conformance::read("bounds");
    assert!(!corpus.initialization_budget.is_empty());
    for case in corpus.initialization_budget {
        let mut remaining = case.initial;
        for (index, call) in case.calls.into_iter().enumerate() {
            let mut file = tempfile::tempfile().unwrap();
            for item in call.boxes {
                if matches!(item.kind, BoxKind::Invalid) {
                    assert_eq!(item.size, 8);
                    // An extended-size header without its required size word.
                    file.write_all(b"\x00\x00\x00\x01free").unwrap();
                    continue;
                }
                let kind = match item.kind {
                    BoxKind::Movie => b"moov",
                    BoxKind::Protection => b"pssh",
                    BoxKind::Media => b"mdat",
                    BoxKind::Invalid => unreachable!("handled above"),
                };
                assert!((8..=128).contains(&item.size));
                file.write_all(&item.size.to_be_bytes()).unwrap();
                file.write_all(kind).unwrap();
                file.write_all(&[0; 120][..item.size as usize - 8]).unwrap();
            }
            let result = drm_initialization_bytes(file, None, &mut remaining, 8);
            let observed = match result {
                Ok(bytes) => ("ok", Some(bytes.len())),
                Err(error) => (error.0, None),
            };
            assert_eq!(
                (observed.0, observed.1, remaining),
                (call.outcome.as_str(), call.retained, call.remaining),
                "{} call {}",
                case.name,
                index + 1,
            );
        }
    }
}
