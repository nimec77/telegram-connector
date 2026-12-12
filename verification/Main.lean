import Telegram.Grants
import Lean.Data.Json

open Lean Telegram

/- Synthetic joined channels in canonical string order, as stored by the API. -/
private def joined := ["10", "2"]

private def grantJson : Grant → Json
  | .none => Json.mkObj [("kind", "none")]
  | .allJoined => Json.mkObj [("kind", "all_joined")]
  | .channels ids => Json.mkObj [("kind", "channels"), ("channel_ids", toJson ids)]

private def status : Decision → Nat
  | .accepted => 200
  | .conflict => 409
  | .excluded => 404

private def renderStep (c : Ceiling) (s : Snapshot) (edit : Edit) (next : Snapshot) : Json :=
  let visible kind := joined.filter (allows c kind next.grant)
  Json.mkObj [
    ("currentGeneration", toJson (edit.generation == s.generation)),
    ("expectedRevision", toJson edit.expectedRevision),
    ("request", grantJson edit.requested),
    ("status", toJson (status (decideEdit c s edit))),
    ("stored", grantJson next.grant),
    ("revision", toJson next.revision),
    ("direct", toJson (visible .direct)),
    ("delegated", toJson (visible .delegated))]

private def trace (c : Ceiling) : Json := Id.run do
  -- Both channels were explicitly granted before the operator set a ceiling.
  let mut s : Snapshot := ⟨1, 1, .channels joined⟩
  let mut steps := #[]
  let fresh (grant : Grant) (state : Snapshot) : Edit :=
    ⟨state.generation, state.revision, grant⟩
  let edits : List (Snapshot → Edit) := [
    fresh (.channels joined),
    fun state => ⟨0, state.revision, .none⟩,
    fun state => ⟨state.generation, state.revision - 1, .none⟩,
    fresh (.channels ["10"]),
    fresh (.channels joined),
    fresh (.channels []),
    fresh (.channels joined),
    fresh .allJoined,
    fresh (.channels joined),
    fresh .none,
    fresh (.channels ["2"]),
    fresh (.channels ["10"]),
    fresh .allJoined,
    fresh .none]
  for makeEdit in edits do
    let edit := makeEdit s
    let next := applyEdit c s edit
    steps := steps.push (renderStep c s edit next)
    s := next
  return Json.mkObj [("ceiling", toJson c), ("steps", toJson steps)]

def main : IO Unit := do
  let ceilings := [none, some [], some ["10"], some ["2"], some joined]
  IO.println (toJson (ceilings.map trace)).compress
