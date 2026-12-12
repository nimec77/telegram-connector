import Telegram.Authorization

namespace Telegram

structure Snapshot where
  generation : Nat
  revision : Nat
  grant : Grant
  deriving BEq

structure Edit where
  generation : Nat
  expectedRevision : Nat
  requested : Grant

inductive Decision
  | accepted
  | conflict
  | excluded
  deriving DecidableEq

/-- Owner edits may retain explicitly stored exclusions. AllJoined has no
    explicit entries and cannot be used to add an excluded channel. -/
def decideEdit (c : Ceiling) (s : Snapshot) (e : Edit) : Decision :=
  if e.generation ≠ s.generation ∨ e.expectedRevision ≠ s.revision then
    .conflict
  else if e.requested.explicitIds.all fun id =>
      s.grant.explicitIds.contains id || eligible c id then
    .accepted
  else
    .excluded

def applyEdit (c : Ceiling) (s : Snapshot) (e : Edit) : Snapshot :=
  if decideEdit c s e = .accepted then
    { s with revision := s.revision + 1, grant := e.requested }
  else s

theorem stale_conflicts (c : Ceiling) (s : Snapshot) (e : Edit)
    (stale : e.generation ≠ s.generation ∨ e.expectedRevision ≠ s.revision) :
    decideEdit c s e = .conflict ∧ applyEdit c s e = s := by
  simp [applyEdit, decideEdit, stale]

theorem rejection_atomic (c : Ceiling) (s : Snapshot) (e : Edit)
    (rejected : decideEdit c s e ≠ .accepted) : applyEdit c s e = s := by
  simp [applyEdit, rejected]

theorem valid_edit_commits (c : Ceiling) (s : Snapshot) (e : Edit)
    (generation : e.generation = s.generation) (revision : e.expectedRevision = s.revision)
    (valid : ∀ id ∈ e.requested.explicitIds,
      id ∉ s.grant.explicitIds → eligible c id = true) :
    decideEdit c s e = .accepted ∧
    applyEdit c s e = { s with revision := s.revision + 1, grant := e.requested } := by
  have accepted : decideEdit c s e = .accepted := by
    simp [decideEdit, generation, revision, List.all_eq_true]
    exact valid
  exact ⟨accepted, by simp [applyEdit, accepted]⟩

theorem excluded_entry_was_stored (c : Ceiling) (s : Snapshot) (e : Edit)
    (id : String) (blocked : eligible c id = false)
    (present : id ∈ (applyEdit c s e).grant.explicitIds) :
    id ∈ s.grant.explicitIds := by
  unfold applyEdit decideEdit at present
  split at present
  · exact present
  · split at present
    next accepted =>
      have check := List.all_eq_true.mp accepted id present
      simpa [blocked] using check
    · exact present

/-- Once removed, a blocked ID stays absent for any sequence of owner edits,
    including stale requests and switches between grant variants. -/
theorem removed_stays_absent (c : Ceiling) (s : Snapshot) (id : String)
    (blocked : eligible c id = false) (absent : id ∉ s.grant.explicitIds)
    (edits : List Edit) :
    id ∉ (edits.foldl (applyEdit c) s).grant.explicitIds := by
  induction edits generalizing s with
  | nil => exact absent
  | cons e rest ih =>
    exact ih (applyEdit c s e) fun h => absent (excluded_entry_was_stored c s e id blocked h)

end Telegram
