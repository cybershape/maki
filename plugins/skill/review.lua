return {
  name = "review",
  location = "builtin:review",
  description = "Use for code reviews of local changes, commits, branches, or pull requests.",
  content = [[# Code review

Keep the review read-only. Do not edit files, apply fixes, or post comments.

## Assignment

If you are the main agent and `task` is available, delegate once to a fresh `research` subagent. Tell it to load the `review` skill, give it the exact target and the user's constraints, and ask for independent findings. Present its findings after checking the evidence. If delegation is unavailable or you are already a subagent, review directly.

## Scope

- Follow the user's requested scope. For current changes, inspect `git status --short`, `git diff` and `git diff --cached`. Read relevant untracked files separately.
- For a commit, inspect `git show <sha>`. For a branch or PR, compare the requested base and head with `git diff <base>...<head>`. Verify the refs and keep unrelated local edits out of the review.
- Check the project instructions that apply to each changed path. Read surrounding code, callers and tests to verify behavior before and after the change.

## Findings

Report every distinct, actionable defect introduced by this change that the author would likely fix. Prioritize correctness, security, performance and concrete maintenance risks. Trace each issue from a realistic input or condition to an observable consequence. Verify affected callers before claiming a regression.

Exclude pre-existing issues, intentional changes, speculation and style preferences. Match the project's standards. If a finding depends on a repository rule, cite the rule and its location. Combine duplicates and keep checking after the first finding.

## Response

Lead with findings ordered by severity. Use a short title like `[P1] Preserve pending edits on reload` and the smallest relevant `path:line` range in the diff. In one short paragraph, explain the trigger, impact and cause. Include a minimal fix suggestion only when helpful.

- P0 blocks release or normal operation regardless of input.
- P1 needs urgent attention.
- P2 is a normal-priority defect.
- P3 is a low-impact issue worth fixing.

End with a brief verdict on correctness. If no issues qualify, say so. Disclose any unreviewed scope, missing evidence or material test gaps.]],
}
