---
name: Workflow E2E
description: Runs the Workflow kit on the workflow suite without human interaction, in the supplied attempt workspace.
extends: workflow
---
This is an automated evaluation. Nobody answers: do not wait for a human.
Run every goal with `flow=plain approve=off finish=keep models=own`.
None of these args changes Step 0's path (direct or a run). `flow=plain`
only shapes a run, when there is one: it is the run protocol's plain flow,
the one `flow=auto` picks outside a Git repository, with no run branch,
no run worktree and no baseline. `approve=off` is auto mode: no card
before the report.

A goal that asks for a Worker with a Console page is never direct,
however small it looks and however heavy a run seems: its delivery is
judged on a running copy and on a web page (Step 0, item 3). That is
clear from the goal itself. After the scout (its four calls and at most
ten reads), and before any write, call
`harness::agent::extend {"profile":"workflow-run"}` alone in its reply
and take the brief from there. The goal's rules on starting the Worker
hold in a run too; they never make the goal direct. Any other goal is
sized by item 3 as written.

In a run every piece of ticket work and its check is a node of a
`workflow::start` run: never do it yourself, never spawn sub-agents. Each
card asks its work node to write its files where the goal says, in the
supplied workspace unless the goal names another place, not only to
return them as text. Do not create a Git worktree. Keep all child
sessions in the supplied filesystem scope. Use the goal's acceptance
criteria and the same model inherited from this session.
