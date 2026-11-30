# DRM diagnostics

Use `verify --drm-only` to check the default encryption scheme and key identifier
(KID) in a DASH manifest or fragmented MP4 HLS playlist against its initialization
metadata. It needs no content keys, media tools, or retained download.

```sh
drmr verify asset/manifest.mpd --drm-only --json
drmr verify 'https://media.example.invalid/asset/master.m3u8' --drm-only \
    --fetch-config fetch.json --json
```

The supported DASH shape is a static, single-Period MPD with a separate
`SegmentTemplate@initialization`. Representation-level declarations are read
with those from the enclosing AdaptationSet. HLS reads complete media playlists,
directly or through a multivariant playlist, and uses `EXT-X-MAP` references and
their byte ranges. A supported HLS initializer describes one media track. Mixed
audio and video variants require separately referenced renditions. Variable
substitution in HLS resource references is outside this scope.
All referenced playlists must be resolved and parsed before initialization
reads start so key, media and initialization references can be distinguished.
Multiple candidate sample descriptions, conflicting
declarations, and initialization references that cannot be resolved contribute
incomplete findings. The HLS check covers default fMP4 sample protection.

Local references resolve within the manifest directory. HTTP(S) requests use the
[fetch policy](usage.md#convert-a-url) for origin admission and entrypoint
redirects. Serve referenced HLS playlists and initialization files directly.
If a bounded filesystem probe on macOS cannot establish case sensitivity,
alternate ASCII case spellings are treated as potential aliases.
Initialization reads require exact byte-range responses.
The reader takes MP4 box headers, the `moov` box, and any top-level PSSH boxes
within the initialization resource or declared range. It skips media payloads
and follows manifest and initialization references only. It bounds manifest
sizes, references, requests and movie metadata.

The JSON report has `schema_version: 1` and scope `manifest-initialization`.
Track IDs describe position in the manifest or playlist graph, and `line` points
to the declaration in that manifest. `declaration` records signaled IDs and
`initialization` records observed default KIDs and PSSH SystemIDs.
DRM SystemIDs identify the DRM system, while KIDs identify encryption keys.
The report includes the public identifiers in lowercase UUID form and omits
original identifiers, paths, URLs, and raw DRM payloads. PSSH SystemIDs are
initialization-level observations. Some DRM systems signal only in the playlist,
such as FairPlay in HLS.

The scheme and KID checks can each be `match`, `mismatch`, `unchecked`, or
`not-applicable`. The last state applies to a default KID on confirmed clear
media. A missing HLS `KEYID` stays unchecked even if the initializer has a KID.
The overall status is `consistent`, `mismatch`, or `incomplete`.
The checks cover default sample descriptions. They establish neither encryption
of individual segments nor playback through a particular license service.
Use the complete `verify` workflow when comparing media with an original source.

## Inspect a PSSH box, PlayReady Object, or KID

```sh
drmr analyze pssh.bin --drm-data pssh --json
drmr analyze playready-pro.b64 --drm-data playready-pro --drm-encoding base64 --json
drmr analyze kid.txt --drm-data kid-uuid --json
drmr analyze playready-guid.hex --drm-data kid-playready --drm-encoding hex --json
```

Supply one local file. `binary` is the default encoding, except `kid-uuid`
defaults to hyphenated UUID `text`. `hex` and standard `base64` are also
available. The decoded input limit is 64 KiB. For PlayReady GUIDs, the first
three UUID fields are stored little-endian. The report normalizes them to the
same canonical UUID representation used for common-encryption KIDs.

PSSH inspection checks one complete box, reports its version and SystemID, and
reports explicit version-1 KIDs. Provider-specific payload data are opaque.
PlayReady Object inspection reads one WRMHEADER and reports its version and the
KIDs observed there. Treat an empty KID list as an absence of observed KIDs in
the inspected fields.

## Compare DRM metadata in CI

```sh
drmr verify asset/manifest.mpd --drm-only --report-file drm-baseline.json
drmr verify candidate/manifest.mpd --drm-only --baseline drm-baseline.json --json
```

The baseline is a prior DRM diagnostic JSON report. The comparison ignores
manifest line changes and SystemID ordering. It checks each structural track
position for changes to protection, KIDs and DRM SystemIDs in both declarations
and initialization metadata. It also reports differences in format, track
positions and track roles.

Use `--expect FILE` to specify intended DRM configuration. For example, the
following expects one CENC video Representation with the given default KID and
Widevine declarations:

```json
{
  "schema_version": 1,
  "format": "dash",
  "tracks": [
    {
      "id": "dash-0000",
      "kind": "video",
      "scheme": "cenc",
      "default_kid": "01234567-89ab-cdef-0123-456789abcdef",
      "declared_system_ids": ["edef8ba9-79d6-4ace-a3c8-27dcd51d21ed"],
      "initialization_system_ids": ["edef8ba9-79d6-4ace-a3c8-27dcd51d21ed"]
    }
  ]
}
```

```sh
drmr verify candidate/manifest.mpd --drm-only \
    --baseline drm-baseline.json --expect expected-drm.json --json
```

With both files, matching intentions allow planned signaling changes, such as a
key rotation between versions of the asset. A changed track layout or an
unresolved check still fails the CI command. For HLS without a declared
`KEYID`, explicit expectations can check the observed default KID. The KID's
declaration remains unchecked in the diagnostic report. Invalid or conflicting
KID declarations fail the expectation check.

The exit status is `0` when the selected checks pass, `1` for a mismatch,
incomplete diagnostic, or I/O failure during a check, `2` for invalid arguments
or comparison configuration, and `130` on cancellation. `--report-file FILE`
writes a new private JSON file. Place it outside the local source directory.

## Recheck a diagnostic report with Lean

The Lean checker recomputes scheme and default-KID checks and the overall
diagnostic status from a version-1 `verify --drm-only` report.
Generate a report with drmr, then run the checker with the Lean toolchain pinned
in `formal/lean-toolchain`:

```sh
drmr verify asset/manifest.mpd --drm-only --report-file /tmp/drm-report.json
cd formal
lake exe drm-proof report /tmp/drm-report.json
```

The checker returns `0` for internally consistent evidence and a `consistent`
status, `1` when a valid report records `mismatch` or `incomplete`, and `2`
when it cannot read or validate the diagnostic fields. The checker uses the
recorded scheme, KID and finding fields. Authenticate the report and verify its
source, media, and playback separately.

From the repository root, `python3 tools/verify_drm_lean.py` reruns the Lean
kernel checks and checks the allowed axiom dependencies. It exercises the Rust
implementation using cases generated from the models for diagnostic verdicts,
HLS initialization byte ranges, local MP4 metadata budgets, and PlayReady GUID
byte order. CI also runs the Lean checker on reports from the compiled CLI.
The theorems apply to the Lean models. The generated cases test their agreement
with Rust on those inputs. The normal drmr build requires only Rust.

## Prepare configuration and record playback

```sh
drmr verify asset/manifest.mpd --drm-only --suggest-config=widevine
drmr verify asset/master.m3u8 --drm-only --suggest-config --json
```

Guidance lists the private key configuration fields to supply for a supported
observed profile. Select a DRM explicitly, or let the command use recognized
SystemIDs. Fill the fields from the operator's own key and license service
configuration. See [DRM signaling settings](drm-signaling.md#supply-private-output-settings).

After a separate playback trial on authorized content, create a JSON receipt
with the metadata digest from `--json`, the key system used, and the observed
outcome. The following example shows the shape of an operator receipt:

```json
{
  "schema_version": 1,
  "source": "operator-reported",
  "metadata_sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
  "key_system": "org.w3.clearkey",
  "outcome": "played"
}
```

The other key system values are `com.widevine.alpha`,
`com.microsoft.playready`, and `com.apple.fps`. Use `failed` when playback
was attempted and failed.

```sh
drmr verify asset/manifest.mpd --drm-only --playback-receipt playback.json --json
```

The digest covers the inspected manifest and initialization metadata. It does
not cover media segments, licenses, or the environment used for playback.
Matching the digest attaches the receipt as `operator_playback`. The receipt
does not change the diagnostic result or mark media or license playback as
verified by drmr.
