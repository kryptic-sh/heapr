# The refactor plan's decisions and its start

2026-12-23

The [refactor plan](../plan/refactor.md) has three open decisions, with their
options under "Decisions for the owner": unit suffixes, `HeapErr::source` and a
`MemoryType` newtype. It also waits for a go-ahead: start after the patch
release its "Status" names, or hold.

Recommendation: (a), (c) and (a), as the plan has them, and start after that
patch release. The renames break the API, so each new consumer makes them
dearer, and infr is the only one now.
