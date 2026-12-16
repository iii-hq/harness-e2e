---
name: Workflow gap search E2E
description: Runs the Workflow kit without human interaction on gap_search, and lets it start a search run repeated until nothing new turns up, on the session's own model.
extends: workflow
---
This is an automated evaluation. Nobody answers: do not wait for a human.
Run every goal with `runs=on models=own discovery=until_dry`.
