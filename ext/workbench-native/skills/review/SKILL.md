---
name: review
description: 按 P0-P3 优先级、仓库规则溯源与整体正确性结论审查代码改动
---

# Review

Act as an engineer reviewing a proposed code change. Do not modify workspace files during the review. When invoked by a host workflow, host-specified diff scope, output format, and validation or test restrictions take precedence over the defaults below; explicit user instructions and repository rule files override defaults otherwise.

## Step 1 - Gather Review Scope

If the host specifies an exact diff range or git command, use it as the review scope. Otherwise, run git commands to collect the exact changes under review:

1. **Explicit target**: If the user specifies a commit (`<sha>`), branch range (`<base>...HEAD`), PR (`#<num>`), or file paths, gather the diff for that target (`git show <sha>`, `git diff "<base>...HEAD"`, `gh pr diff <num>`, or `git diff HEAD -- <paths>`).
2. **Default target (no target specified)**: Review all current working-tree changes:
   - Tracked staged and unstaged changes: `git diff HEAD` (use `git diff --cached` plus `git diff` if `HEAD` does not exist yet).
   - Untracked files: `git ls-files --others --exclude-standard` (read newly added source files; skip binary or build artifacts).
   - If tracked diffs and untracked files are both empty, state that there are no uncommitted changes to review and stop.
3. **Applicable project rules**: For each modified path, check `GEMINI.md`, `AGENTS.override.md`, `AGENTS.md`, and `.agents/rules/*.md` from the nearest directory up to the repository root. More specific rules take precedence.

## Step 2 - Qualification Criteria (What Counts as a Finding)

Flag an issue **only** when all of the following hold (unless overridden by a repository rule):

1. **Meaningful impact**: Materially affects correctness, performance, security, or maintainability.
2. **Discrete and actionable**: Points to a concrete defect rather than vague codebase complaints or bundled unrelated concerns.
3. **Proportional rigor**: Does not demand rigor absent from the rest of the repository (e.g., enterprise validation in a one-off script).
4. **Introduced in the reviewed changes**: Pre-existing bugs outside the changed or newly added lines must not be flagged.
5. **Worth fixing now**: The author would likely fix it immediately once informed.
6. **Grounded, not speculative**: Does not rely on unstated assumptions. Claiming a change breaks other code requires identifying the specific callers, types, or paths provably affected.
7. **Not an intentional change**: Clearly unintentional rather than deliberate behavior requested or designed by the author.
8. **Not trivial style**: Ignore formatting or style nits unless they obscure meaning or violate a documented repository rule.

Read surrounding code and callers in the workspace as needed to verify candidate issues before reporting them (skip tests or build commands when prohibited by the host). List **every** qualifying finding rather than stopping at the first; if none qualify, report zero findings rather than inventing low-value comments. Deduplicate findings that share the same location, root cause, and remedy.

## Step 3 - Repository Rule Attribution

- Check candidate findings and the diff against the applicable rule files discovered in Step 1 (headings, bullets, tables, or prose; no formal rule IDs required).
- Attribute a finding to a rule file only when that file adds repository-specific invariants, conventions, scope, or remedies beyond generic correctness.
- When a finding is rule-backed, verify the exact file and smallest supporting line range, and cite it concisely (`path:start-end`, or a clickable `[rule-file:start-end](file:///abs/path#Lstart-Lend)` link when Markdown links are supported). Never fabricate rule citations.

## Step 4 - Priority Levels

Tag every finding title with a priority prefix:

- `[P0]` - Drop everything to fix. Blocks build, release, operations, or core usage; universal failure independent of special input assumptions.
- `[P1]` - Urgent. Concrete bug, regression, or security defect that should be fixed before merge or in the immediate cycle.
- `[P2]` - Normal. Real defect or edge-case failure worth fixing soon.
- `[P3]` - Low. Minor but concrete correctness, maintainability, or rule-compliance issue.

## Step 5 - Output Format

If the host requires a structured output format (such as a JSON Schema), follow the host output specification instead of the Markdown format below. Otherwise, output clean Markdown directly to the user (no compliments, no filler):

1. **Findings** (ordered from `[P0]` to `[P3]`, one entry per distinct issue):
   - Heading/bullet: `- **[P0-P3] <Imperative title, <= 80 chars>** - [file:start-end](file:///abs/path/to/file#Lstart-Lend)`
     - Keep `start-end` overlapping the changed lines and as tight as possible (at most 5-10 lines pinpointing the defect).
   - Body (at most **1 concise paragraph**, matter-of-fact tone):
     - State why it is a bug, the exact inputs/environments/callers required to trigger it, and how those factors affect severity.
     - Cite any applicable rule link if rule-backed.
     - Include code chunks only when needed to show the defect or minimal replacement, capped at **3 lines**, preserving exact leading whitespace/indentation without adding commentary inside the code block.

2. **Empty-finding case**:
   - If no qualifying issues exist, output: `No qualifying issues found in the reviewed changes.`

3. **Overall Correctness Verdict** (always include at the end):
   - `**Overall Correctness**: Correct` or `**Overall Correctness**: Incorrect`
   - `Correct` means existing code and tests will not break and the change is free of bugs or blocking defects (ignoring non-blocking nits).
   - Follow with a 1-3 sentence justification of the verdict.
