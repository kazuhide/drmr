import DrmProofs.Verdicts

set_option autoImplicit false

namespace DrmProofs.Report

open Lean
open DrmProofs.Verdicts

private structure Signaling where
  scheme : Option String
  keyIds : List String

private def canonicalKid (value : String) : Bool :=
  let fields := value.splitOn "-"
  fields.map String.length == [8, 4, 4, 4, 12] &&
    fields.all (fun field => field.toList.all ("0123456789abcdef".toList.contains ·))

private def signaling (value : Json) : Except String Signaling := do
  let scheme ← value.getObjValAs? (Option String) "scheme"
  let keyIds ← value.getObjValAs? (List String) "key_ids"
  unless keyIds.all canonicalKid do
    throw "invalid KID spelling"
  return ⟨scheme, keyIds⟩

private def knownScheme (scheme : Option String) : Option String :=
  scheme.filter (fun name => ["clear", "cenc", "cbcs", "cens", "cbc1"].contains name)

private def single (values : List String) : Option String :=
  match values with
  | [value] => some value
  | _ => none

private def compareObserved (declared observed : Option String) : Check :=
  match declared, observed with
  | some left, some right => if left == right then .matched else .mismatched
  | _, _ => .unchecked

private def checkText : Check → String
  | .matched => "match"
  | .mismatched => "mismatch"
  | .unchecked => "unchecked"
  | .notApplicable => "not-applicable"

/-- Recompute the per-track checks from the public fields of a DRM diagnostic report. -/
private def trackFacts (track : Json) : Except String TrackFacts := do
  let declaration ← signaling (← track.getObjVal? "declaration")
  let initialization ← track.getObjVal? "initialization"
  let (scheme, kid) ← match initialization with
    | .null => pure (Check.unchecked, Check.unchecked)
    | value => do
      let observed ← signaling value
      if observed.keyIds.contains "00000000-0000-0000-0000-000000000000" then
        throw "invalid observed KID"
      let scheme := compareObserved (knownScheme declaration.scheme) (knownScheme observed.scheme)
      let kid := if declaration.scheme == some "clear" && observed.scheme == some "clear"
          && declaration.keyIds.isEmpty then
        Check.notApplicable
      else
        compareObserved (single declaration.keyIds) (single observed.keyIds)
      pure (scheme, kid)
  unless (← track.getObjValAs? String "scheme_check") == checkText scheme
      && (← track.getObjValAs? String "key_id_check") == checkText kid do
    throw "track checks disagree with recorded metadata"
  let findings ← track.getObjValAs? (List String) "findings"
  return { scheme, kid, findings := !findings.isEmpty }

/-- Check internal evidence and status for a version-1 DRM initialization report. -/
def verify (report : Json) : Except String Status := do
  unless (← report.getObjValAs? Nat "schema_version") == 1
      && (← report.getObjValAs? String "scope") == "manifest-initialization"
      && ["dash", "hls"].contains (← report.getObjValAs? String "format")
      && !(← report.getObjValAs? Bool "media_verified")
      && !(← report.getObjValAs? Bool "license_playback_verified") do
    throw "unsupported diagnostic report"
  let findings ← report.getObjValAs? (List String) "findings"
  let tracks ← report.getObjValAs? (Array Json) "tracks"
  if tracks.size > 128 then
    throw "too many diagnostic tracks"
  let facts ← tracks.toList.mapM trackFacts
  let result := verdict (!findings.isEmpty) facts
  unless (← report.getObjValAs? String "status") == statusText result do
    throw "status disagrees with recorded evidence"
  return result

end DrmProofs.Report
