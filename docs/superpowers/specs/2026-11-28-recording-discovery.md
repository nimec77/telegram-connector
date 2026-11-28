# Discover readable group recordings

An archive with a direct API read credential needs to reconcile the owner's current recording choices with its own grant. The snapshot must be safe to use for both additions and removals.

Return typed group references in lexical order. Identify a period by its account generation, typed group, and existing opt-in epoch. Capture the journal head at opt-in and sign the advertised replay position with the journal's existing cursor key. An empty period can start at sequence zero. Retention advances the readable boundary and changes its state to `truncated`. Report `unknown` when historical storage cannot distinguish opt-in from an older period.

Intersect local grant, selection and policy before obtaining the recording account's existing lease. Require affirmative or negative membership evidence for each candidate, within the original request deadline. Abort a stale snapshot on grant, link or selection changes. Polling must leave consent, capture and journal entries alone.
