import Lean

set_option autoImplicit false

namespace DrmProofs.Verdicts

inductive Check where
  | matched | mismatched | unchecked | notApplicable
  deriving DecidableEq

structure TrackFacts where
  scheme : Check
  kid : Check
  findings : Bool
  deriving DecidableEq

inductive Status where
  | consistent | mismatch | incomplete
  deriving DecidableEq

def statusText : Status → String
  | .consistent => "consistent"
  | .mismatch => "mismatch"
  | .incomplete => "incomplete"

def hasMismatch (track : TrackFacts) : Bool :=
  decide (track.scheme = .mismatched ∨ track.kid = .mismatched)

abbrev Confirmed (track : TrackFacts) : Prop :=
  track.findings = false ∧ track.scheme = .matched ∧
    (track.kid = .matched ∨ track.kid = .notApplicable)

def confirmed (track : TrackFacts) : Bool := decide (Confirmed track)

def verdict (presentationFindings : Bool) (tracks : List TrackFacts) : Status :=
  if tracks.any hasMismatch then .mismatch
  else if presentationFindings = false ∧ tracks ≠ [] ∧ tracks.all confirmed = true then
    .consistent
  else .incomplete

theorem mismatch_precedence (presentationFindings : Bool) (tracks : List TrackFacts)
    (mismatch : ∃ track ∈ tracks, track.scheme = .mismatched ∨ track.kid = .mismatched) :
    verdict presentationFindings tracks = .mismatch := by
  obtain ⟨track, member, failed⟩ := mismatch
  have detected : tracks.any hasMismatch = true :=
    List.any_eq_true.mpr ⟨track, member, decide_eq_true failed⟩
  simp [verdict, detected]

theorem verdict_consistent_iff (presentationFindings : Bool) (tracks : List TrackFacts) :
    verdict presentationFindings tracks = .consistent ↔
      presentationFindings = false ∧ tracks ≠ [] ∧ ∀ track ∈ tracks, Confirmed track := by
  constructor
  · intro consistent
    unfold verdict at consistent
    split at consistent
    · contradiction
    · split at consistent
      · rename_i complete
        rcases complete with ⟨noFindings, nonempty, allConfirmed⟩
        refine ⟨noFindings, nonempty, ?_⟩
        intro track member
        exact of_decide_eq_true (List.all_eq_true.mp allConfirmed track member)
      · contradiction
  · rintro ⟨noFindings, nonempty, allConfirmed⟩
    have checked : tracks.all confirmed = true :=
      List.all_eq_true.mpr (fun track member => decide_eq_true (allConfirmed track member))
    have clean : tracks.any hasMismatch = false := by
      apply List.any_eq_false.mpr
      intro track member
      rcases allConfirmed track member with ⟨_, scheme, kid⟩
      rcases kid with kid | kid <;> simp [hasMismatch, scheme, kid]
    simp [verdict, clean, noFindings, nonempty, checked]

inductive Format where
  | hls | dash
  deriving DecidableEq

inductive DefaultKidFinding where
  | undeclared | invalid | conflicting | unresolved | absent | additional
  deriving DecidableEq

inductive ExpectationStatus where
  | matched | mismatched | incomplete
  deriving DecidableEq

/-- The expectation for one protected track with a matched scheme, no declared KID,
and one valid observed default KID. `expectedKidMatches` compares that observed KID
with the explicit expectation. -/
def defaultKidVerdict (format : Format) (presentationFindings : Bool)
    (finding : DefaultKidFinding) (expectedKidMatches : Bool) : ExpectationStatus :=
  if expectedKidMatches = false then .mismatched
  else if format = .hls ∧ presentationFindings = false ∧ finding = .undeclared then .matched
  else .incomplete

theorem default_kid_expectation_match_iff (format : Format) (presentationFindings : Bool)
    (finding : DefaultKidFinding) (expectedKidMatches : Bool) :
    defaultKidVerdict format presentationFindings finding expectedKidMatches = .matched ↔
      (format = .hls ∧ presentationFindings = false ∧ finding = .undeclared) ∧
        expectedKidMatches = true := by
  cases expectedKidMatches with
  | false => simp [defaultKidVerdict]
  | true =>
    by_cases allowed : format = .hls ∧ presentationFindings = false ∧ finding = .undeclared
    · simp [defaultKidVerdict, allowed]
    · simp [defaultKidVerdict, allowed]

theorem explicit_kid_finding_cannot_match (format : Format) (presentationFindings : Bool)
    (finding : DefaultKidFinding) (expectedKidMatches : Bool)
    (problem : finding = .invalid ∨ finding = .conflicting ∨ finding = .unresolved) :
    defaultKidVerdict format presentationFindings finding expectedKidMatches ≠ .matched := by
  intro matched
  have undeclared := (default_kid_expectation_match_iff _ _ _ _ |>.mp matched).1.2.2
  rcases problem with problem | problem | problem <;> rw [problem] at undeclared <;>
    cases undeclared

private def checkText : Check → String
  | .matched => "match"
  | .mismatched => "mismatch"
  | .unchecked => "unchecked"
  | .notApplicable => "not-applicable"

private def flags : List Bool := [false, true]

private def checks : List Check := [.matched, .mismatched, .unchecked, .notApplicable]

private def trackFacts : List TrackFacts :=
  checks.flatMap fun scheme => checks.flatMap fun kid => flags.map fun findings =>
    { scheme, kid, findings }

theorem every_track_fact_is_enumerated (track : TrackFacts) : track ∈ trackFacts := by
  rcases track with ⟨scheme, kid, findings⟩
  cases scheme <;> cases kid <;> cases findings <;> decide

private def trackLists : List (List TrackFacts) :=
  [[]] ++ trackFacts.map (fun track => [track]) ++
    trackFacts.flatMap (fun first => trackFacts.map (fun second => [first, second]))

private def trackJson (track : TrackFacts) : Lean.Json :=
  Lean.Json.mkObj [
    ("scheme", Lean.toJson (checkText track.scheme)),
    ("kid", Lean.toJson (checkText track.kid)),
    ("findings", Lean.toJson track.findings)]

private def statusCases : List Lean.Json :=
  flags.flatMap fun findings => trackLists.map fun tracks =>
    Lean.Json.mkObj [
      ("presentation_findings", Lean.toJson findings),
      ("tracks", Lean.Json.arr (tracks.map trackJson).toArray),
      ("expected", Lean.toJson (statusText (verdict findings tracks)))]

private def findingTexts : DefaultKidFinding → List String
  | .undeclared => ["default-kid-not-declared"]
  | .invalid => ["hls-key-id-invalid"]
  | .conflicting => ["hls-key-id-conflict"]
  | .unresolved => ["hls-default-kid-unresolved"]
  | .absent => []
  | .additional => ["default-kid-not-declared", "initialization-evidence-missing"]

private def formatText : Format → String
  | .hls => "hls"
  | .dash => "dash"

private def expectationText : ExpectationStatus → String
  | .matched => "match"
  | .mismatched => "mismatch"
  | .incomplete => "incomplete"

private def defaultKidCases : List Lean.Json :=
  let formats : List Format := [.hls, .dash]
  let findings : List DefaultKidFinding := [.undeclared, .invalid, .conflicting, .unresolved, .absent, .additional]
  formats.flatMap fun format => flags.flatMap fun presentationFindings =>
    findings.flatMap fun finding => flags.map fun expectedKidMatches =>
      Lean.Json.mkObj [
        ("format", Lean.toJson (formatText format)),
        ("presentation_findings", Lean.toJson presentationFindings),
        ("track_findings", Lean.toJson (findingTexts finding)),
        ("expected_kid_matches", Lean.toJson expectedKidMatches),
        ("expected", Lean.toJson (expectationText
          (defaultKidVerdict format presentationFindings finding expectedKidMatches)))]

def cases : Lean.Json :=
  Lean.Json.mkObj [
    ("status", Lean.Json.arr statusCases.toArray),
    ("hls_default_kid", Lean.Json.arr defaultKidCases.toArray)]

end DrmProofs.Verdicts
