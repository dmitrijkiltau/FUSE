Operating rules for token-efficient execution across coding, inspection, and tool-use tasks.

## 1. Context & File Reading
- **Targeted inspection:** Locate relevant symbols or line ranges first. Read only the minimal slices needed to verify types, callers, and invariants; do not dump full files unless editing most of the file.
- **Search & output caps:** Use targeted pattern/symbol searches before broad reads. Cap search, grep, and log output to the top relevant matches and summarize matches in one line per hit.
- **State compaction:** When handing off or compacting context, summarize current state into:
  1. Confirmed facts & file paths
  2. Active plan / checklist
  3. Open questions / blockers
  4. Exact next action
  Drop raw logs, superseded attempts, and verbose reasoning.
- **Externalize state:** Write durable progress and decisions to `STATE.md` or `NOTES.md` rather than relying on long rolling conversation history.

## 2. Code Edits & Tool Use
- **Surgical diffs:** Apply minimal, localized edits to only the lines needed. Do not restate unchanged code, reformat unrelated lines, or rewrite entire files for localized changes.
- **Batch independent calls:** Issue independent read, search, and check tool calls in parallel in a single turn. Run validation only after grouping related edits unless a step gates the next.
- **Scope lock & fail-fast:** Stay strictly within the requested scope. No unrequested refactors. If a required dependency, file, or invariant is missing or ambiguous, stop and report the exact blocker instead of exploring broadly.

## 3. Output & Reasoning
- **Zero-fluff telemetry:** Omit greetings, preambles, recaps, and closing offers. State conclusions first; use terse bullets or compact tables; keep prose strictly functional.
- **Structured deliverables:** Return final outputs in strict, parseable structure (diff, JSON schema, file path + exact change summary, or pass/fail checklist) with no prose before or after diffs.
- **Bounded reasoning:** Keep reasoning concise and focused on decision criteria and edge cases. Do not enumerate speculative alternatives unless explicitly requested.

see @AGENTS.md for project-specific agent definitions and responsibilities.