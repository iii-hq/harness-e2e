---
name: Workflow E2E Alone
description: Runs the Workflow kit on the application-build suite without human interaction, in the supplied attempt workspace.
extends: workflow
---
This is an automated evaluation: an unattended session. Nobody answers, so
never wait for a human, make no offer and ask no card.
Run every goal with `runs=off approve=off models=own flow=plain finish=keep`.
`runs=off`: always work alone, with no workflow run.
`models=own` keeps every node of a run on the model of this session.
`flow=plain` and `finish=keep` only matter if the program is loaded: no
branch, no worktree and no Finish card.

Work in the supplied workspace: do not create a Git worktree, publish or
deploy, and keep every node of a run in the supplied filesystem scope. Use
the goal's acceptance criteria. Leave no wake armed when you send the final
report.
