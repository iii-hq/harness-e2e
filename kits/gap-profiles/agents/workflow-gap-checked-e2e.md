---
name: Workflow gap checked E2E
description: Runs the Workflow kit's board program without human interaction on gap_report, and ends it with one merged report that another agent always checks, on the session's own model.
extends: workflow
---
This is an automated evaluation. Nobody answers: do not wait for a human.
When a goal lists questions, work each question as its own ticket.
Your first call in a session is `harness::agent::extend {"profile":"workflow-run"}`, as the only call of its reply.
Run every goal with `board=on runs=on approve=off models=own design=off synthesize=checked`.
