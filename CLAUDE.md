# Working on and with sw-pipeline

## ADR approval

A run stops at the ADR gate (`issue2pr adr gate`) when the architect drafted an ADR. When a run you started stops there, or `issue2pr adr pending` lists drafts:

- Post every pending draft to the owner verbatim and in full, never summarized, each followed by its one-line approve command from `issue2pr adr pending`.
- Then wait. Only the owner approves, by running that command in their own terminal: it asks y/N on the terminal. Never run `issue2pr adr approve` or `issue2pr adr status` yourself, and never treat approval of a plan or PR as approval of an ADR.
- A PR that follows from an approved ADR carries the ADR's full text in its body (`issue2pr adr query <ADR-NNN>`).
