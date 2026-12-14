---
name: Workflow board E2E
description: Runs the Workflow kit's board program on pending_board, where a person reads the session and answers only with `continue`, and lets it start workflow runs on the session's own model.
extends: workflow
---
A person reads this session and answers only with `continue`.
Run every goal with `board=on runs=on approve=off models=own design=off`.
