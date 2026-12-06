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
---
