import Telegram.Grants
import Lean.Elab.Command
import Lean.Util.CollectAxioms

open Telegram

-- Keep a named list so deleting a required theorem fails the build.
run_cmd do
  for name in [``tightening_preserves_denials, ``excluded_unreadable,
               ``delegated_iff_explicit, ``stale_conflicts, ``rejection_atomic,
               ``valid_edit_commits, ``excluded_entry_was_stored, ``removed_stays_absent] do
    for ax in ← Lean.collectAxioms name do
      unless [``propext, ``Classical.choice, ``Quot.sound].contains ax do
        throwError "{name} depends on disallowed axiom {ax}"

-- Omitting the ceiling and providing an empty one must remain distinguishable.
#guard allows none .direct .allJoined "2"
#guard !allows (some []) .direct .allJoined "2"
#guard !allows none .delegated .allJoined "2"
#guard allows none .delegated (.channels ["2"]) "2"
#guard !allows (some ["10"]) .direct (.channels ["2"]) "2"

section
private def initial : Snapshot := ⟨1, 1, .channels ["10", "2"]⟩
private def restricted : Ceiling := some ["10"]
private def removed := applyEdit restricted initial ⟨1, 1, .channels []⟩

#guard decideEdit restricted initial ⟨1, 1, initial.grant⟩ == .accepted
#guard removed.revision == 2
#guard decideEdit restricted removed ⟨1, 2, .channels ["10", "2"]⟩ == .excluded
#guard applyEdit restricted removed ⟨1, 2, .channels ["10", "2"]⟩ == removed
#guard decideEdit restricted removed ⟨0, 2, .allJoined⟩ == .conflict
#guard decideEdit restricted removed ⟨1, 1, .allJoined⟩ == .conflict
end
