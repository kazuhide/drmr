import DrmProofs

set_option autoImplicit false

open Lean

private def maxReportBytes : Nat := 2 * 1024 * 1024

private def readReport (path : System.FilePath) : IO String := do
  let metadata ← path.metadata
  if metadata.type != .file || metadata.byteSize.toNat > maxReportBytes then
    throw (IO.userError "report size or type is unsupported")
  let bytes ← IO.FS.withFile path .read fun handle =>
    handle.read (USize.ofNat (maxReportBytes + 1))
  if bytes.size > maxReportBytes then
    throw (IO.userError "report exceeds size limit")
  match String.fromUTF8? bytes with
  | some report => pure report
  | none => throw (IO.userError "report is not UTF-8")

private def verifyFile (path : String) : IO UInt32 := do
  let parsed ← try
    pure (Json.parse (← readReport path))
  catch _ =>
    pure (Except.error "invalid report file")
  match parsed.bind DrmProofs.Report.verify with
  | .ok status =>
    let name := DrmProofs.Verdicts.statusText status
    IO.println ((Json.mkObj [
      ("diagnostic_checks_verified", toJson true), ("status", toJson name)
    ]).compress)
    pure (if name == "consistent" then 0 else 1)
  | .error _ =>
    IO.eprintln "DRM report is invalid or disagrees with its recorded evidence"
    pure 2

def main (args : List String) : IO UInt32 := do
  match args with
  | ["cases"] =>
    let corpus := Json.mkObj [
      ("verdicts", DrmProofs.Verdicts.cases),
      ("bounds", DrmProofs.Bounds.cases),
      ("kid", DrmProofs.Kid.cases)
    ]
    IO.println corpus.compress
    pure 0
  | ["report", path] => verifyFile path
  | _ =>
    IO.eprintln "Usage: drm-proof report FILE or drm-proof cases"
    pure 2
