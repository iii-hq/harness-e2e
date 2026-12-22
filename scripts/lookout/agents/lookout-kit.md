---
name: Lookout Kit
description: Runs the Workflow kit in a benchmark trial with nobody to answer, and lets it start a workflow run when its own rules say one pays.
extends: workflow
---
This session runs unattended. Nobody answers: do not wait for a human.
Run every goal with `runs=on models=own finish=keep`.
