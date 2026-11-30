import Lean

namespace DrmProofs.Kid

/-- The input index for each output octet. The first three GUID fields have widths 4, 2, and 2. -/
def sourceIndex (output : Fin 16) : Fin 16 :=
  match output.val with
  | 0 => ⟨3, by decide⟩
  | 1 => ⟨2, by decide⟩
  | 2 => ⟨1, by decide⟩
  | 3 => ⟨0, by decide⟩
  | 4 => ⟨5, by decide⟩
  | 5 => ⟨4, by decide⟩
  | 6 => ⟨7, by decide⟩
  | 7 => ⟨6, by decide⟩
  | _ => output

/-- The conversion selects existing octets, independently of their values. -/
def reverseFields {α : Type u} (input : Fin 16 → α) (output : Fin 16) : α :=
  input (sourceIndex output)

theorem sourceIndex_involution : ∀ output : Fin 16, sourceIndex (sourceIndex output) = output := by
  decide

theorem sourceIndex_injective {a b : Fin 16} (same : sourceIndex a = sourceIndex b) : a = b :=
  (sourceIndex_involution a).symm.trans
    ((congrArg sourceIndex same).trans (sourceIndex_involution b))

theorem sourceIndex_surjective (input : Fin 16) : ∃ output, sourceIndex output = input :=
  ⟨sourceIndex input, sourceIndex_involution input⟩

theorem reverseFields_involution {α : Type u} (input : Fin 16 → α) (output : Fin 16) :
    reverseFields (reverseFields input) output = input output :=
  congrArg input (sourceIndex_involution output)

private theorem suffixShape {value : Nat} (suffix : 8 ≤ value) :
    ∃ offset, value = offset + 8 := by
  induction suffix with
  | refl => exact ⟨0, rfl⟩
  | step _ ih =>
    obtain ⟨offset, equal⟩ := ih
    exact ⟨offset + 1, congrArg Nat.succ equal⟩

theorem reverseFields_preserves_suffix {α : Type u} (input : Fin 16 → α) (output : Fin 16)
    (suffix : 8 ≤ output.val) : reverseFields input output = input output := by
  obtain ⟨value, bound⟩ := output
  obtain ⟨offset, rfl⟩ := suffixShape suffix
  rfl

private abbrev Octets := Fin 16 → UInt8

private def positions : List (Fin 16) := List.finRange 16

private def hexDigit (value : Nat) : Char :=
  Char.ofNat (if value < 10 then '0'.toNat + value else 'a'.toNat + (value - 10))

private def uuidText (bytes : Octets) : String :=
  String.intercalate "" (positions.map fun i =>
    let separator := if [4, 6, 8, 10].contains i.val then "-" else ""
    let value := (bytes i).toNat
    separator ++ String.ofList [hexDigit (value / 16), hexDigit (value % 16)])

private def encodeCase (input : Octets) : Lean.Json :=
  let uuid := reverseFields input
  Lean.Json.mkObj [
    ("input", Lean.toJson (positions.map fun i => (input i).toNat)),
    ("uuid_bytes", Lean.toJson (positions.map fun i => (uuid i).toNat)),
    ("uuid", Lean.toJson (uuidText uuid))]

private def basis : List Lean.Json :=
  positions.map fun position => encodeCase fun i => if i = position then 1 else 0

private def representative : List UInt8 := [0x01, 0x7f, 0x80, 0xff]

private def pairs : List Lean.Json :=
  positions.flatMap fun first =>
    (positions.filter fun second => decide (first.val < second.val)).flatMap fun second =>
      representative.flatMap fun left => representative.map fun right =>
        encodeCase fun i => if i = first then left else if i = second then right else 0

/-- One zero vector, all unit vectors, and every pair of distinct positions with representative bytes. -/
def cases : Lean.Json :=
  Lean.Json.mkObj [
    ("zero", encodeCase (fun _ => 0)),
    ("basis", Lean.Json.arr basis.toArray),
    ("pairs", Lean.Json.arr pairs.toArray)]

end DrmProofs.Kid
