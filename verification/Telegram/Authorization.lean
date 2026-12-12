/- Channel IDs are canonical decimal strings at this boundary. Membership,
   credential verification and OAuth scope checks are separate preconditions. -/
namespace Telegram

abbrev Ceiling := Option (List String)

inductive Credential
  | direct
  | delegated
  deriving DecidableEq

inductive Grant
  | none
  | channels (ids : List String)
  | allJoined
  deriving BEq

def Grant.explicitIds : Grant → List String
  | .channels ids => ids
  | _ => []

/-- An omitted allowlist imposes no ceiling. An empty one denies every ID. -/
def eligible (ceiling : Ceiling) (id : String) : Bool :=
  ceiling.all (·.contains id)

def allows (ceiling : Ceiling) (kind : Credential) (grant : Grant) (id : String) : Bool :=
  eligible ceiling id && match grant with
    | .none => false
    | .channels ids => ids.contains id
    | .allJoined => kind == .direct

theorem tightening_preserves_denials (strict broad : Ceiling) (kind : Credential)
    (grant : Grant) (id : String)
    (narrower : ∀ x, eligible strict x = true → eligible broad x = true)
    (allowed : allows strict kind grant id = true) :
    allows broad kind grant id = true := by
  obtain ⟨permitted, granted⟩ := Bool.and_eq_true_iff.mp allowed
  exact Bool.and_eq_true_iff.mpr ⟨narrower id permitted, granted⟩

theorem excluded_unreadable (ceiling : Ceiling) (kind : Credential) (grant : Grant)
    (id : String) (blocked : eligible ceiling id = false) :
    allows ceiling kind grant id = false := by
  simp [allows, blocked]

theorem delegated_iff_explicit (ceiling : Ceiling) (grant : Grant) (id : String) :
    allows ceiling .delegated grant id = true ↔
      eligible ceiling id = true ∧ id ∈ grant.explicitIds := by
  cases grant <;> simp [allows, Grant.explicitIds]

end Telegram
