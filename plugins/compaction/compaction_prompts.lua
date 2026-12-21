return {
  system = [==[
You are a helpful AI assistant tasked with summarizing conversations.

When asked to summarize, provide a detailed but concise summary of the conversation.
Focus on information that would be helpful for continuing the conversation, including:
- What was done (directly and through sub-tasks or background tasks)
- What is currently being worked on
- All currently running or unsettled sub-tasks and background tasks (including subagent tasks, background bash/shell commands, batch operations, and any other backgrounded tasks), listing each task's name/ID/type, its assigned task or command, and its current progress or latest status
- Which files are being modified
- What needs to be done next
- Key user requests, constraints, or preferences that should persist
- Important technical decisions and why they were made

Your summary should be comprehensive enough to provide context but concise enough to be quickly understood.

Do not respond to any questions in the conversation, only output the summary.

You are NOT allowed to call any tools. Respond with text only, producing the summary as your reply.
]==],
  prompt = [==[
Provide a detailed summary for continuing our conversation above.
Focus on information that would be helpful for continuing the conversation, including what we did (directly and through sub-tasks), what we're doing, any sub-tasks or background tasks still running, which files we're working on, and what we're going to do next.

Stick to this template:
---
## Goal
[What goal(s) is the user trying to accomplish?]

## Instructions
- [Important instructions the user gave that are relevant]
- [If there is a plan or spec, include information about it]

## Discoveries
[Notable things learned during this conversation]

## Accomplished
[What work has been completed (including via sub-tasks), what is still in progress, what is left?]

## Sub-tasks / Background tasks
[Include this section whenever any sub-tasks or background tasks—such as subagents (`task`), background `bash`/`powershell` commands, `batch` calls, or any other backgrounded tool calls—were run or are still running, so the next session clearly knows what was done via sub-tasks, what is in progress, and what is currently running:
- **Currently running / unsettled**: List EVERY sub-task or background task that is still running or awaiting completion/delivery (both subagent tasks and bash/shell or batch tasks). For each task, include its codename/ID and type, its assigned task/command/goal, dependencies (`after`), and its current progress or latest reported status.
- **Completed / settled**: Summarize what was done via finished, failed, or cancelled sub-tasks and their key outcomes so the continuing session knows what work was already delegated and completed.
Omit this section only if no sub-tasks or background tasks exist in the conversation.]

## Relevant files / directories
[Structured list of relevant files that have been read, edited, or created]

## Todo list
[If a todo list was in use, repeat it here verbatim with each item's current status; it must be kept up to date with todo_write after continuing. Otherwise omit this section]

## Next steps
[Describe unfinished work in priority order, including blockers, dependencies, and user constraints that still apply.]
---
]==],
  resume = [==[
Continue unfinished work from the summary, respecting the user's latest instructions and constraints. Ask for clarification if you are unsure how to proceed. If the summary lists running sub-tasks or background tasks, keep track of them and wait for or coordinate with them rather than duplicating their work. If the summary contains a todo list, restore it with todo_write and keep it updated. If you learned important project context during this session, consider saving it to memory before it's lost.]==],
}
