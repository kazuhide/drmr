import Lean

set_option autoImplicit false

/-!
Closed byte ranges and cumulative charging for DRM initialization metadata.
The range model starts at resolved resource identity and well-formed endpoints.
The budget model starts at box selection and accounts for whole selected boxes,
including their headers. Container parsing and I/O behavior are separate.
-/

namespace DrmProofs.Bounds

def maxOffset : Nat := 2 ^ 64 - 1

structure InclusiveRange where
  first : Nat
  last : Nat
  deriving Repr

def Contains (range : InclusiveRange) (offset : Nat) : Prop :=
  range.first ≤ offset ∧ offset ≤ range.last

def Overlaps (left right : InclusiveRange) : Prop :=
  right.first ≤ left.last ∧ left.first ≤ right.last

instance (left right : InclusiveRange) : Decidable (Overlaps left right) :=
  inferInstanceAs (Decidable (right.first ≤ left.last ∧ left.first ≤ right.last))

inductive RangeConflict where
  | keyUri
  | mediaUri
  | mediaRange
  deriving DecidableEq, Repr

def conflictsWith (initialization : InclusiveRange) : Option InclusiveRange → Bool
  | none => true
  | some media => decide (Overlaps initialization media)

/-- A missing media entry is a different resource. A missing range on a known
resource refers to the whole resource. -/
def initializationConflict (key : Bool) (media : Option (List (Option InclusiveRange)))
    (initialization : Option InclusiveRange) : Option RangeConflict :=
  if key then some .keyUri
  else
    match media, initialization with
    | none, _ => none
    | some _, none => some .mediaUri
    | some ranges, some range =>
      if ranges.any (conflictsWith range) then some .mediaRange else none

theorem key_reference_is_rejected (media : Option (List (Option InclusiveRange)))
    (initialization : Option InclusiveRange) :
    initializationConflict true media initialization = some .keyUri := by
  simp [initializationConflict]

theorem unbounded_initialization_is_rejected (media : List (Option InclusiveRange)) :
    initializationConflict false (some media) none = some .mediaUri := by
  simp [initializationConflict]

theorem unbounded_media_is_rejected (initialization : InclusiveRange)
    {media : List (Option InclusiveRange)} (whole : none ∈ media) :
    initializationConflict false (some media) (some initialization) = some .mediaRange := by
  have conflict : media.any (conflictsWith initialization) = true :=
    List.any_eq_true.mpr ⟨none, whole, rfl⟩
  simp [initializationConflict, conflict]

theorem overlapping_media_is_rejected {initialization segment : InclusiveRange}
    {media : List (Option InclusiveRange)} (member : some segment ∈ media)
    (overlap : Overlaps initialization segment) :
    initializationConflict false (some media) (some initialization) = some .mediaRange := by
  have conflict : media.any (conflictsWith initialization) = true :=
    List.any_eq_true.mpr ⟨some segment, member, by simp [conflictsWith, overlap]⟩
  simp [initializationConflict, conflict]

theorem admitted_is_disjoint {initialization segment : InclusiveRange}
    {media : List (Option InclusiveRange)} (member : some segment ∈ media)
    (admitted : initializationConflict false (some media) (some initialization) = none) :
    initialization.last < segment.first ∨ segment.last < initialization.first := by
  have separated : ¬ Overlaps initialization segment := by
    intro common
    rw [overlapping_media_is_rejected member common] at admitted
    contradiction
  unfold Overlaps at separated
  omega

theorem admitted_has_no_shared_byte {initialization segment : InclusiveRange}
    {media : List (Option InclusiveRange)} (member : some segment ∈ media)
    (admitted : initializationConflict false (some media) (some initialization) = none)
    {offset : Nat} (inside : Contains initialization offset) :
    ¬ Contains segment offset := by
  have separated := admitted_is_disjoint member admitted
  unfold Contains at inside ⊢
  omega

theorem exclusive_end_fits_u64 {last fileLength : Nat}
    (withinFile : last < fileLength) (boundedFile : fileLength ≤ maxOffset) :
    last + 1 ≤ maxOffset := by
  omega

/-- The continuation receives the post-debit balance. An unaffordable read has
no continuation result. -/
def debitThen {α : Type} (remaining size : Nat) (read : Nat → α) : Option α :=
  if size ≤ remaining then some (read (remaining - size)) else none

theorem debit_before_read {α : Type} {remaining size : Nat} (read : Nat → α)
    (affordable : size ≤ remaining) :
    debitThen remaining size read = some (read (remaining - size)) := by
  simp [debitThen, affordable]

theorem unaffordable_read_is_rejected {α : Type} {remaining size : Nat} (read : Nat → α)
    (tooLarge : remaining < size) :
    debitThen remaining size read = none := by
  simp [debitThen, Nat.not_le.mpr tooLarge]

inductive Event where
  | selected (size : Nat) (readable : Bool)
  | skipped
  | malformed
  deriving Repr

inductive Outcome where
  | ready
  | invalidBox
  | sizeLimit
  | missingMovie
  deriving DecidableEq, Repr

structure Scan where
  remaining : Nat
  attempted : Nat
  outcome : Outcome
  deriving Repr

def scan : List Event → Nat → Scan
  | [], remaining => ⟨remaining, 0, .ready⟩
  | .skipped :: rest, remaining => scan rest remaining
  | .malformed :: _, remaining => ⟨remaining, 0, .invalidBox⟩
  | .selected size readable :: rest, remaining =>
    (debitThen remaining size fun balance =>
      let result := if readable then scan rest balance else ⟨balance, 0, .invalidBox⟩
      { result with attempted := size + result.attempted }).getD ⟨remaining, 0, .sizeLimit⟩

theorem scan_conserves_budget (events : List Event) (remaining : Nat) :
    (scan events remaining).attempted + (scan events remaining).remaining = remaining := by
  induction events generalizing remaining with
  | nil => simp [scan]
  | cons event rest ih =>
    cases event with
    | skipped => exact ih remaining
    | malformed => simp [scan]
    | selected size readable =>
      by_cases fits : size ≤ remaining
      · cases readable
        · simp [scan, debitThen, fits]
        · simp [scan, debitThen, fits]
          have prior := ih (remaining - size)
          omega
      · simp [scan, debitThen, fits]

theorem scan_cannot_exceed_budget (events : List Event) (remaining : Nat) :
    (scan events remaining).attempted ≤ remaining := by
  have conserved := scan_conserves_budget events remaining
  omega

theorem attempts_share_one_budget (first second : List Event) (initial : Nat) :
    let earlier := scan first initial
    let later := scan second earlier.remaining
    earlier.attempted + later.attempted + later.remaining = initial := by
  dsimp
  have firstCharge := scan_conserves_budget first initial
  have laterCharge := scan_conserves_budget second (scan first initial).remaining
  omega

theorem failed_payload_keeps_charge {remaining size : Nat} (rest : List Event)
    (affordable : size ≤ remaining) :
    scan (.selected size false :: rest) remaining = ⟨remaining - size, size, .invalidBox⟩ := by
  simp [scan, debitThen, affordable]

theorem scan_append (earlier later : List Event) (remaining : Nat) :
    scan (earlier ++ later) remaining =
      let prefixResult := scan earlier remaining
      if prefixResult.outcome = .ready then
        let suffixResult := scan later prefixResult.remaining
        { suffixResult with attempted := prefixResult.attempted + suffixResult.attempted }
      else prefixResult := by
  induction earlier generalizing remaining with
  | nil =>
    simp [scan]
  | cons event rest ih =>
    cases event with
    | skipped => exact ih remaining
    | malformed => simp [scan]
    | selected size readable =>
      by_cases fits : size ≤ remaining
      · cases readable
        · simp [scan, debitThen, fits]
        · simp [scan, debitThen, fits, ih]
          split <;> simp_all [Nat.add_assoc]
      · simp [scan, debitThen, fits]

theorem invalid_later_box_keeps_charge (earlier later : List Event) (remaining : Nat)
    (completed : (scan earlier remaining).outcome = .ready) :
    scan (earlier ++ .malformed :: later) remaining =
      { scan earlier remaining with outcome := .invalidBox } := by
  rw [scan_append]
  simp [scan, completed]

private def rangeJson : Option InclusiveRange → Lean.Json
  | none => .null
  | some range => .arr #[Lean.toJson range.first, Lean.toJson range.last]

private def conflictCode : RangeConflict → String
  | .keyUri => "hls-init-reuses-key-uri"
  | .mediaUri => "hls-init-reuses-media-uri"
  | .mediaRange => "hls-init-overlaps-media-range"

private def rangeCase (name : String) (key : Bool)
    (media : Option (List (Option InclusiveRange))) (init : Option InclusiveRange) : Lean.Json :=
  Lean.Json.mkObj [
    ("name", Lean.toJson name),
    ("key", Lean.toJson key),
    ("media", match media with
      | none => .null
      | some ranges => .arr (ranges.map rangeJson).toArray),
    ("initialization", rangeJson init),
    ("conflict", Lean.toJson ((initializationConflict key media init).map conflictCode))
  ]

private def hlsRanges : Array Lean.Json := #[
  rangeCase "different-resource-whole-initialization" false none none,
  rangeCase "whole-initialization-on-media-resource" false (some [some ⟨8, 16⟩]) none,
  rangeCase "whole-segment-on-initialization-resource" false (some [none]) (some ⟨0, 7⟩),
  rangeCase "another-media-reference-is-unbounded" false
    (some [some ⟨8, 16⟩, none]) (some ⟨0, 7⟩),
  rangeCase "same-resource-used-as-a-key" true (some [some ⟨8, 16⟩]) (some ⟨0, 7⟩),
  rangeCase "adjacent-later-media" false (some [some ⟨8, 16⟩]) (some ⟨0, 7⟩),
  rangeCase "touching-inclusive-endpoints" false (some [some ⟨7, 16⟩]) (some ⟨0, 7⟩),
  rangeCase "adjacent-earlier-media" false (some [some ⟨0, 7⟩]) (some ⟨8, 16⟩),
  rangeCase "initialization-contained-in-media" false (some [some ⟨0, 16⟩]) (some ⟨7, 9⟩),
  rangeCase "one-of-several-media-ranges-collides" false
    (some [some ⟨0, 7⟩, some ⟨16, 32⟩, some ⟨12, 20⟩]) (some ⟨8, 12⟩),
  rangeCase "ranges-on-either-side" false
    (some [some ⟨0, 7⟩, some ⟨16, 31⟩]) (some ⟨8, 15⟩),
  rangeCase "equal-endpoints-form-one-byte" false
    (some [some ⟨0, 0⟩]) (some ⟨0, 0⟩),
  rangeCase "touching-at-u64-maximum" false
    (some [some ⟨maxOffset, maxOffset⟩]) (some ⟨maxOffset - 1, maxOffset⟩),
  rangeCase "adjacent-at-u64-maximum" false
    (some [some ⟨maxOffset, maxOffset⟩]) (some ⟨maxOffset - 1, maxOffset - 1⟩)
]

private inductive FixtureBox where
  | movie (size : Nat)
  | protection (size : Nat)
  | media (size : Nat)
  | invalid

private def FixtureBox.event : FixtureBox → Event
  | .movie size | .protection size => .selected size true
  | .media _ => .skipped
  | .invalid => .malformed

private def FixtureBox.isMovie : FixtureBox → Bool
  | .movie _ => true
  | _ => false

private def FixtureBox.json (box : FixtureBox) : Lean.Json :=
  let (kind, size) := match box with
    | .movie size => ("movie", size)
    | .protection size => ("protection", size)
    | .media size => ("media", size)
    | .invalid => ("invalid", 8)
  Lean.Json.mkObj [("kind", Lean.toJson kind), ("size", Lean.toJson size)]

private def Outcome.code : Outcome → String
  | .ready => "ok"
  | .invalidBox => "invalid-mp4-box"
  | .sizeLimit => "mp4-metadata-size-limit"
  | .missingMovie => "mp4-initialization-missing"

private def budgetCalls : List (List FixtureBox) → Nat → List Lean.Json
  | [], _ => []
  | boxes :: rest, remaining =>
    let result := scan (boxes.map FixtureBox.event) remaining
    let outcome :=
      if result.outcome = .ready ∧ boxes.any FixtureBox.isMovie = false
      then .missingMovie else result.outcome
    let row := Lean.Json.mkObj [
      ("boxes", .arr (boxes.map FixtureBox.json).toArray),
      ("remaining", Lean.toJson result.remaining),
      ("outcome", Lean.toJson outcome.code),
      ("retained", Lean.toJson (if outcome = .ready then some result.attempted else none))
    ]
    row :: budgetCalls rest result.remaining

private def budgetCase (name : String) (initial : Nat) (calls : List (List FixtureBox)) : Lean.Json :=
  Lean.Json.mkObj [
    ("name", Lean.toJson name),
    ("initial", Lean.toJson initial),
    ("calls", .arr (budgetCalls calls initial).toArray)
  ]

private def initializationBudget : Array Lean.Json := #[
  budgetCase "exact-budget" 20 [[.protection 12, .movie 8]],
  budgetCase "one-byte-short" 19 [[.protection 12, .movie 8]],
  budgetCase "malformed-follow-up-keeps-earlier-charges" 24
    [[.movie 8, .protection 8, .invalid], [.movie 8], [.movie 8]],
  budgetCase "only-selected-boxes-are-charged" 8 [[.media 96, .movie 8]],
  budgetCase "debits-across-initializations" 24
    [[.movie 8, .protection 8], [.protection 8, .movie 8], [.movie 8]],
  budgetCase "malformed-first-box-does-not-spend-budget" 12 [[.invalid], [.movie 8]],
  budgetCase "missing-movie-keeps-protection-box-charge" 8 [[.protection 8]],
  budgetCase "maximum-u64-budget" maxOffset [[.movie 16, .protection 8]]
]

/-- Deterministic boundary fixtures consumed by the Rust conformance tests. -/
def cases : Lean.Json :=
  Lean.Json.mkObj [
    ("hls_ranges", .arr hlsRanges),
    ("initialization_budget", .arr initializationBudget)
  ]

end DrmProofs.Bounds
