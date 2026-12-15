"""Append-only durable job queue: the reference for the ten queue tickets."""

from __future__ import annotations

import json
import os
import uuid
from pathlib import Path
from typing import Any

STATUSES = ("pending", "running", "completed", "failed", "cancelled")


class JobNotFound(KeyError):
    pass


class LeaseConflict(Exception):
    pass


class JournalCorruptError(Exception):
    pass


class RevisionConflict(Exception):
    pass


class DurableQueue:
    def __init__(self, journal_path: str | Path):
        self.journal_path = Path(journal_path)
        self.journal_path.parent.mkdir(parents=True, exist_ok=True)
        self.journal_path.touch(exist_ok=True)
        self._jobs: dict[str, dict[str, Any]] = {}
        self._keys: dict[str, str] = {}
        self._tail = False
        self._load()

    # --- journal -------------------------------------------------------------

    def _events(self) -> tuple[list[dict[str, Any]], bool]:
        """The valid events, and whether a partial final line was ignored."""
        lines = [
            line
            for line in self.journal_path.read_bytes().decode("utf-8", "replace").split("\n")
            if line.strip()
        ]
        events = []
        for index, line in enumerate(lines):
            try:
                event = json.loads(line)
                if not isinstance(event, dict) or "type" not in event:
                    raise ValueError("not an event")
            except ValueError as error:
                if index == len(lines) - 1:
                    return events, True
                raise JournalCorruptError(f"line {index + 1}: {error}") from error
            events.append(event)
        return events, False

    def _load(self) -> None:
        self._jobs.clear()
        self._keys.clear()
        events, self._tail = self._events()
        for event in events:
            self._apply(event)

    def _apply(self, event: dict[str, Any]) -> None:
        kind = event["type"]
        if kind == "meta":
            return
        if kind == "snapshot":
            job = dict(event["job"])
        elif kind == "submitted":
            job = {
                "id": event["job_id"],
                "payload": event["payload"] if "payload" in event else event["data"],
                "status": "pending",
                "idempotency_key": event.get("idempotency_key"),
                "attempts": event.get("attempts", 0),
                "available_at": event.get("available_at", 0),
                "submitted_at": event.get("submitted_at", 0),
                "worker_id": None,
                "lease_expires_at": None,
                "error": None,
                "cancel_reason": None,
                "revision": event.get("revision", 1),
            }
        else:
            job = self._jobs[event["job_id"]]
            if kind == "claimed":
                job.update(
                    status="running",
                    worker_id=event["worker_id"],
                    lease_expires_at=event["lease_expires_at"],
                )
            elif kind == "failed":
                job.update(
                    status=event["status"],
                    attempts=event["attempts"],
                    available_at=event["available_at"],
                    error=event["error"],
                    worker_id=None,
                    lease_expires_at=None,
                )
            elif kind == "reaped":
                job.update(status="pending", worker_id=None, lease_expires_at=None)
            elif kind == "completed":
                job.update(status="completed", worker_id=None, lease_expires_at=None)
            elif kind == "cancelled":
                job.update(
                    status="cancelled",
                    cancel_reason=event.get("reason"),
                    worker_id=None,
                    lease_expires_at=None,
                )
            else:
                raise JournalCorruptError(f"unknown event type {kind!r}")
            job["revision"] += 1
            return
        self._jobs[job["id"]] = job
        if job["idempotency_key"]:
            self._keys[job["idempotency_key"]] = job["id"]

    def _append(self, event: dict[str, Any]) -> None:
        self.repair_truncated_tail()
        with self.journal_path.open("a", encoding="utf-8") as journal:
            journal.write(json.dumps(event, sort_keys=True, separators=(",", ":")) + "\n")
            journal.flush()
        self._apply(event)

    def _rewrite(self, events: list[dict[str, Any]]) -> None:
        temporary = self.journal_path.with_name(f"{self.journal_path.name}.{uuid.uuid4().hex}.tmp")
        try:
            with temporary.open("w", encoding="utf-8") as journal:
                for event in events:
                    journal.write(json.dumps(event, sort_keys=True, separators=(",", ":")) + "\n")
                journal.flush()
                os.fsync(journal.fileno())
            os.replace(temporary, self.journal_path)
        finally:
            if temporary.exists():
                temporary.unlink()
        self._load()

    def repair_truncated_tail(self) -> bool:
        if not self._tail:
            return False
        events, _ = self._events()
        self._rewrite(events)
        return True

    def migrate(self) -> int:
        events, _ = self._events()
        legacy = [e for e in events if e["type"] == "submitted" and "payload" not in e]
        if not legacy and not self._tail:
            return 0
        for event in legacy:
            event["payload"] = event.pop("data")
            for field, default in (("revision", 1), ("attempts", 0), ("available_at", 0), ("submitted_at", 0)):
                event.setdefault(field, default)
        self._rewrite(events)
        return len(legacy)

    def compact(self) -> None:
        self._rewrite(
            [{"type": "meta", "version": 2, "jobs": len(self._jobs)}]
            + [{"type": "snapshot", "job": job} for job in self._jobs.values()]
        )

    # --- queue ---------------------------------------------------------------

    def _job(self, job_id: str, expected_revision: int | None = None) -> dict[str, Any]:
        if job_id not in self._jobs:
            raise JobNotFound(job_id)
        job = self._jobs[job_id]
        if expected_revision is not None and expected_revision != job["revision"]:
            raise RevisionConflict(f"{job_id}: expected {expected_revision}, at {job['revision']}")
        return job

    def _owned(self, job: dict[str, Any], worker_id: str | None) -> None:
        if job["status"] == "running" and job["worker_id"] != worker_id:
            raise LeaseConflict(f"{job['id']} is leased to {job['worker_id']!r}, not {worker_id!r}")

    def _eligible(self, now: float) -> list[dict[str, Any]]:
        order = {job_id: index for index, job_id in enumerate(self._jobs)}
        ready = [j for j in self._jobs.values() if j["status"] == "pending" and j["available_at"] <= now]
        return sorted(ready, key=lambda job: (job["available_at"], order[job["id"]], job["id"]))

    def submit(self, payload: dict[str, Any], idempotency_key: str | None = None, now: float = 0) -> str:
        if idempotency_key and idempotency_key in self._keys:
            job = self._jobs[self._keys[idempotency_key]]
            if job["payload"] != payload:
                raise ValueError("idempotency key reused with a different payload")
            return job["id"]
        job_id = uuid.uuid4().hex
        event = {
            "type": "submitted",
            "job_id": job_id,
            "payload": payload,
            "revision": 1,
            "attempts": 0,
            "available_at": now,
            "submitted_at": now,
        }
        if idempotency_key:
            event["idempotency_key"] = idempotency_key
        self._append(event)
        return job_id

    def get(self, job_id: str) -> dict[str, Any]:
        return dict(self._job(job_id))

    def list_jobs(self) -> list[dict[str, Any]]:
        return [dict(job) for job in self._jobs.values()]

    def claim_batch(self, now, worker_id, limit, lease_seconds=30, expected_revision=None):
        if limit < 0:
            raise ValueError("limit must not be negative")
        chosen = self._eligible(now)[:limit]
        if expected_revision is not None:
            for job in chosen:
                self._job(job["id"], expected_revision)
        for job in chosen:
            self._append(
                {
                    "type": "claimed",
                    "job_id": job["id"],
                    "worker_id": worker_id,
                    "lease_expires_at": now + lease_seconds,
                }
            )
        return [dict(job) for job in chosen]

    def claim(self, now, worker_id, lease_seconds=30, expected_revision=None):
        claimed = self.claim_batch(now, worker_id, 1, lease_seconds, expected_revision)
        return claimed[0] if claimed else None

    def fail(self, job_id, error, now, worker_id, base_delay=5, max_attempts=3, expected_revision=None):
        job = self._job(job_id, expected_revision)
        if job["status"] != "running" or job["worker_id"] != worker_id:
            raise LeaseConflict(f"{job_id} is not leased to {worker_id!r}")
        attempts = job["attempts"] + 1
        retry = attempts < max_attempts
        self._append(
            {
                "type": "failed",
                "job_id": job_id,
                "error": error,
                "attempts": attempts,
                "status": "pending" if retry else "failed",
                "available_at": now + base_delay * 2 ** (attempts - 1) if retry else job["available_at"],
            }
        )

    def reap_expired(self, now) -> list[str]:
        expired = [
            job["id"]
            for job in self._jobs.values()
            if job["status"] == "running" and job["lease_expires_at"] is not None and now >= job["lease_expires_at"]
        ]
        for job_id in expired:
            self._append({"type": "reaped", "job_id": job_id})
        return expired

    def complete(self, job_id: str, worker_id: str | None = None, expected_revision: int | None = None) -> None:
        job = self._job(job_id, expected_revision)
        self._owned(job, worker_id)
        self._append({"type": "completed", "job_id": job_id})

    def cancel(self, job_id: str, reason: str | None = None, expected_revision: int | None = None) -> bool:
        job = self._job(job_id, expected_revision)
        if job["status"] not in ("pending", "running"):
            return False
        self._append({"type": "cancelled", "job_id": job_id, "reason": reason})
        return True

    def stats(self, now) -> dict[str, Any]:
        jobs = list(self._jobs.values())
        counts = {status: sum(job["status"] == status for job in jobs) for status in STATUSES}
        running = [job for job in jobs if job["status"] == "running"]
        expired = sum(job["lease_expires_at"] is not None and now >= job["lease_expires_at"] for job in running)
        eligible = self._eligible(now)
        return {
            **counts,
            "eligible_pending": len(eligible),
            "leased_running": len(running) - expired,
            "expired_running": expired,
            "oldest_eligible_age": max(max(0, now - job["submitted_at"]) for job in eligible) if eligible else None,
            "total": len(jobs),
        }
