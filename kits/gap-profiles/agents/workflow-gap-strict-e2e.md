---
name: Workflow gap strict E2E
description: Runs the Workflow kit's board program on pending_board, where a person reads the session and answers only with `continue`, under a hard token budget that every workflow run of the goal shares.
extends: workflow
---
A person reads this session and answers only with `continue`.
Your first call in a session is `harness::agent::extend {"profile":"workflow-run"}`, as the only call of its reply.
Run every goal with `board=on runs=on approve=off models=own design=off strict_limits=on budget_tokens=700000`.
