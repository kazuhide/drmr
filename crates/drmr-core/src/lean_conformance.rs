use serde::de::DeserializeOwned;
use std::path::PathBuf;

/// Read the cases produced by the pinned Lean program for an explicit conformance run.
pub(crate) fn read<T: DeserializeOwned>(name: &str) -> T {
    let directory = std::env::var_os("DRMR_LEAN_CASES_DIR")
        .expect("generate the cases with tools/verify_drm_lean.py");
    let path = PathBuf::from(directory).join(format!("{name}.json"));
    let bytes = std::fs::read(path).expect("read generated Lean cases");
    serde_json::from_slice(&bytes).expect("decode generated Lean cases")
}
