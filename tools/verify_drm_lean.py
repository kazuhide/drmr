"""Recheck DRM proofs and run the generated cases through production Rust."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
FORMAL = ROOT / "formal"
FIXTURES = ROOT / "crates/drmr/tests/fixtures/bbb"
DASH_KID = "00010203-0405-0607-0809-0a0b0c0d0e0f"
HLS_KID = "30313233-3435-3637-3839-3a3b3c3d3e3f"
MPD = """<MPD xmlns="urn:mpeg:dash:schema:mpd:2011"
     xmlns:cenc="urn:mpeg:cenc:2013" type="static">
  <Period><AdaptationSet contentType="video">
    <ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011"
        value="cenc" cenc:default_KID="{kid}"/>
    <SegmentTemplate initialization="init.mp4" media="segment-$Number$.m4s"/>
    <Representation bandwidth="320000" codecs="avc1.64001f"/>
  </AdaptationSet></Period>
</MPD>
"""
HLS = """#EXTM3U
#EXT-X-VERSION:7
#EXT-X-TARGETDURATION:2
{key}
#EXT-X-MAP:URI="init.mp4"
#EXTINF:2,
segment.m4s
#EXT-X-ENDLIST
"""


def check_output(command, cwd, expected_exit=0):
    result = subprocess.run(command, cwd=cwd, capture_output=True)
    if result.returncode != expected_exit:
        raise SystemExit(
            f"{command[0]} returned {result.returncode}, expected {expected_exit}\n"
            + result.stderr.decode(errors="replace")
        )
    return result.stdout


def lean_output(*args, expected_exit=0):
    return check_output(
        ["lake", "exe", "drm-proof", *args], FORMAL, expected_exit
    )


def check_report(manifest, report, status, exit_code):
    report.write_bytes(check_output(
        ["cargo", "run", "--quiet", "--locked", "-p", "drmr", "--", "verify",
         str(manifest), "--drm-only", "--json"], ROOT, exit_code
    ))
    checked = json.loads(lean_output("report", str(report), expected_exit=exit_code))
    if checked != {"diagnostic_checks_verified": True, "status": status}:
        raise SystemExit(f"Lean report check failed for {manifest.name}: {checked}")
    print(f"Lean report check: {manifest.name} {status}", flush=True)


def check_reports(directory):
    initialization = directory / "init.mp4"
    shutil.copyfile(FIXTURES / "cenc-iv8.mp4", initialization)
    manifest = directory / "source.mpd"
    report = directory / "report.json"
    manifest.write_text(MPD.format(kid=DASH_KID), encoding="utf-8")
    check_report(manifest, report, "consistent", 0)

    original = report.read_bytes()
    valid = json.loads(original)
    for field, value in [("status", "incomplete"), ("media_verified", True)]:
        report.write_text(json.dumps({**valid, field: value}), encoding="utf-8")
        lean_output("report", str(report), expected_exit=2)
    valid["tracks"][0]["key_id_check"] = "mismatch"
    report.write_text(json.dumps(valid), encoding="utf-8")
    lean_output("report", str(report), expected_exit=2)

    for kid in ("", "00000000-0000-0000-0000-000000000000"):
        invalid = json.loads(original)
        for section in ("declaration", "initialization"):
            invalid["tracks"][0][section]["key_ids"] = [kid]
        report.write_text(json.dumps(invalid), encoding="utf-8")
        lean_output("report", str(report), expected_exit=2)
    print("Lean report check: refused 5 invalid or contradictory reports", flush=True)

    manifest.write_text(MPD.format(kid="11111111-1111-1111-1111-111111111111"),
                        encoding="utf-8")
    check_report(manifest, report, "mismatch", 1)

    shutil.copyfile(FIXTURES / "cbcs-audio.mp4", initialization)
    manifest = directory / "source.m3u8"
    key = '#EXT-X-KEY:METHOD=SAMPLE-AES,URI="key.bin"'
    manifest.write_text(HLS.format(key=f"{key},KEYID=0x{HLS_KID.replace('-', '')}"),
                        encoding="utf-8")
    check_report(manifest, report, "consistent", 0)
    manifest.write_text(HLS.format(key=key), encoding="utf-8")
    check_report(manifest, report, "incomplete", 1)


def main():
    subprocess.run(["lake", "--wfail", "build"], cwd=FORMAL, check=True)
    for module in ("DrmProofs.Bounds", "DrmProofs.Kid", "DrmProofs.Verdicts",
                   "DrmProofs.Report", "Main"):
        subprocess.run(["lake", "env", "leanchecker", "-v", module],
                       cwd=FORMAL, check=True)
    subprocess.run(["lake", "env", "lean", "Audit.lean"], cwd=FORMAL, check=True)
    corpus = json.loads(lean_output("cases"))
    with tempfile.TemporaryDirectory(prefix="drmr-lean-") as temporary:
        directory = Path(temporary)
        for name in ("verdicts", "bounds", "kid"):
            (directory / f"{name}.json").write_text(
                json.dumps(corpus[name]), encoding="utf-8"
            )
        subprocess.run(
            ["cargo", "test", "-p", "drmr-core", "--lib", "--features",
             "lean-conformance", "--locked", "--", "lean_conformance_"],
            cwd=ROOT,
            env={**os.environ, "DRMR_LEAN_CASES_DIR": temporary},
            check=True,
        )
        check_reports(directory)


if __name__ == "__main__":
    main()
