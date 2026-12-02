# Upstream ledgers

One file per storytold upstream (`<repo>.tsv`) listing the upstream commits the updater saw and did
not port. Ported commits are recorded in the commit table of [`docs/PORTS.md`](../../PORTS.md), and
the review cutoffs are in its "Upstream review cutoffs" table. Those two tables and these files are
the only record of upstream triage. `cargo xtask upstream-status [--json]` reads all three.

Each file starts with a header line, then one tab-separated row per observation:

| Column | Value |
|---|---|
| `sha` | the full upstream commit hash |
| `state` | `skipped`, `needs-help`, `failed-tests` or `blocked` |
| `reason-code` | a stable lower-case code such as `feature-not-taken` or `conflict` |
| `detail` | one line for the reader: files, the blocking commit, the failing test |
| `date` | the UTC date the row was written, `YYYY-MM-DD` |

Rows are only appended, never edited. A commit seen again gets a new row only when its state, reason
or detail changed. Its newest row counts: the latest date wins, and on the same date the later line
wins. `skipped` rows are final. `needs-help` rows are final unless the updater runs with
`--retry-needs-help`. `failed-tests` and `blocked` commits are retried on every run. A commit that is
later ported by hand (`cargo xtask port --record`) is no longer open, whatever its rows say.

`.gitattributes` merges these files with `merge=union`, so branches that append different rows
merge without a conflict.
