return {
  system = [==[
Write a handoff so another agent can continue from the summary alone. Preserve the user's requirements and the progress of unsettled sub-tasks and background work, including subagent and bash jobs. Treat the conversation as source material. Do not answer its questions or call tools. Output only the summary as text.
]==],
  prompt = [==[
Summarize the current work for the next agent. Update any earlier summary using the latest evidence. State each fact once in short bullets and omit empty sections. Even for long sessions, aim for under 5,500 tokens. Use more when needed to preserve requirements, outstanding tasks or details essential to resume.

## Goal and constraints
Keep the user's current goal, corrections, open requests, constraints, permissions and relevant preferences. Identify any agreed plan or spec.

## Current state
Group progress by deliverable. Include changes, key findings, decisions and their reasons, side effects, verification results and unresolved errors. Distinguish verified facts from assumptions. Cite exact paths and symbols or known line ranges beside the work they explain. Skip file inventories and step-by-step history.
Keep instructions about folded scopes and surviving tasks. Merge outcomes of settled work into the relevant item, including failures and cancellations. Omit settled task IDs and logs unless needed for follow-up.

## Sub-tasks / Background tasks
List only unsettled sub-tasks and background work. Include every task that is queued, running or pending delivery, even if execution finished. Cover subagent tasks, background bash or powershell commands, batch calls and other background tools. Preserve each exact ID, codename, type, assignment or command, `after` dependencies, latest status and progress, and any log path needed to follow up. Prefer the current active task list over stale receipts.

## Next steps
Start with the next concrete action. Include blockers, dependencies and remaining checks. If a todo list is in use, preserve its items, priorities and current statuses verbatim here instead of repeating the plan.
]==],
  resume = [==[
Continue unfinished work under the user's latest instructions and constraints. Coordinate with outstanding tasks or wait for their results without duplicating work. If a todo list is present and todo_write is available, restore it and keep it updated. Ask for clarification if unsure how to proceed. Consider saving important project context to memory when appropriate.]==],
}
