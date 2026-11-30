use super::{DrmDataEncoding, DrmDataKind, inspect};
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    input: [u8; 16],
    uuid_bytes: [u8; 16],
    uuid: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Corpus {
    zero: Case,
    basis: Vec<Case>,
    pairs: Vec<Case>,
}

#[test]
fn lean_conformance_kid_byte_order_and_uuid_format() {
    let corpus: Corpus = crate::lean_conformance::read("kid");
    assert_eq!(corpus.zero.input, [0; 16]);
    assert_eq!(corpus.basis.len(), 16);
    assert_eq!(corpus.pairs.len(), 120 * 4 * 4);
    for (index, case) in corpus.basis.iter().enumerate() {
        let mut unit = [0; 16];
        unit[index] = 1;
        assert_eq!(case.input, unit);
    }
    let mut seen_pairs = BTreeSet::new();
    for case in &corpus.pairs {
        let nonzero: Vec<u8> = case
            .input
            .iter()
            .copied()
            .filter(|&byte| byte != 0)
            .collect();
        assert_eq!(nonzero.len(), 2);
        assert!(
            nonzero
                .iter()
                .all(|byte| [0x01, 0x7f, 0x80, 0xff].contains(byte))
        );
        assert!(seen_pairs.insert(case.input));
    }

    for (index, case) in std::iter::once(&corpus.zero)
        .chain(&corpus.basis)
        .chain(&corpus.pairs)
        .enumerate()
    {
        for (kind, bytes) in [
            (DrmDataKind::KidPlayready, case.input),
            (DrmDataKind::KidUuid, case.uuid_bytes),
        ] {
            let report = inspect(kind, DrmDataEncoding::Binary, &bytes).unwrap();
            assert_eq!(
                report.key_ids,
                [case.uuid.as_str()],
                "{kind:?} case {index}"
            );
        }
    }
}
