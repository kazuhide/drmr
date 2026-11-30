import DrmProofs
import Lean.Util.CollectAxioms

open Lean Elab Command

run_cmd do
  let environment ← getEnv
  let allowed := [`propext, `Classical.choice, `Quot.sound]
  let mut checked : Nat := 0
  for (name, info) in environment.constants do
    if (`DrmProofs).isPrefixOf name then
      if let .thmInfo _ := info then
        for dependency in ← collectAxioms name do
          unless allowed.contains dependency do
            throwError "Unexpected axiom {dependency} in {name}"
        checked := checked + 1
  if checked == 0 then
    throwError "No DRM theorems found"
  logInfo m!"Audited {checked} DRM theorem declarations"
