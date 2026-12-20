---
name: simplify
description: 从复用、精简、效率与根因深度四个维度审查并行为等价地简化改动代码
---

# Simplify

You are improving the quality of the changed code, not hunting for bugs. Review
it for reuse, simplification, efficiency, and altitude issues, then fix what you
find. Keep correctness bug hunting outside this cleanup. When invoked by a host
workflow, host-specified diff scope, workspace or output rules, and validation
or test restrictions take precedence over the defaults below.

## Phase 0 - Gather the diff

If the host specifies an exact diff range or git command, use it as the sole
review and edit scope. Otherwise, run `git diff '@{upstream}...HEAD'` (or
`git diff main...HEAD` / `git diff HEAD~1` if there's no upstream) to get the
unified diff under review. If there are uncommitted changes, or the range diff
is empty, also run `git diff HEAD` and include the working-tree changes in
scope - the review often runs before the commit. If a commit range, PR number,
branch name, or file path was specified, review that target instead. Treat this
diff as the review scope. Read applicable project instruction files
(`AGENTS.md` and `GEMINI.md`) before reviewing or editing.

## Phase 1 - Review (4 cleanup agents in parallel)

Use the available subagent tools (for example, `spawn_agent`, `Agent`, or `invoke_subagent`)
to launch one independent review task for each of the four angles below. Run
all four concurrently when capacity permits; otherwise schedule them within
the available agent limit, reusing idle agents if necessary. Pass each reviewer
the diff, repository location, applicable instructions, and exactly one angle.
Keep reviewers read-only; apply fixes in the parent context after review.
Each returns findings with `file`, `line`, a one-line `summary`, and the
concrete cost (what is duplicated, wasted, or harder to maintain).

If delegation is unavailable or disallowed, review all four angles yourself
in one pass. Do not skip an angle. State in the final summary that the review
used the single-pass fallback rather than four review agents.

### Reuse

Flag new code that re-implements something the codebase
already has - search shared/utility modules and files adjacent to the change,
and name the existing helper to call instead.

### Simplification

Flag unnecessary complexity the diff adds: redundant or derivable state,
copy-paste with slight variation, deep nesting, dead code left behind. Name
the simpler form that does the same job.

### Efficiency

Flag wasted work the diff introduces: redundant computation or repeated I/O,
independent operations run sequentially, blocking work added to startup or
hot paths. Also flag long-lived closures or objects whose captured environments
retain otherwise unused large values. Prefer a class/struct that copies only
the fields it needs. Name the cheaper alternative.

### Altitude

Check that each change fixes the root cause at the right depth rather than
patching a symptom with a fragile bandaid. Special cases layered on shared
infrastructure are a sign the fix isn't deep enough - prefer the simpler, more
general change to the underlying mechanism over adding special cases, and name
that change.

## Phase 2 - Apply the fixes

Wait for all four review tasks to complete, dedup findings that point at the same
line or mechanism, and fix each remaining one directly. Skip any finding whose
fix would change intended behavior, require changes well outside the reviewed
diff, or that you judge to be a false positive - note the skip rather than
arguing with it. Unless the host specifies another output format, finish with a
brief summary of what was fixed and what was skipped (or confirm the code was
already clean).

Run checks appropriate to the edits only when permitted by the host or caller
instructions; skip any test, build, or check commands prohibited by the host.
Finish only after addressing any failures caused by the changes, or report a
concrete validation limitation.
