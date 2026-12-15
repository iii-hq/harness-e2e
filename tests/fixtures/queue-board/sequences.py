# Seeded random work on one queue. No reference is needed: each sequence is
# random valid calls, and after every step it checks invariants the ticket
# texts state. The runner keeps this file; the session never sees it.
# Run as `python3 -c` with the tree as the working directory and the
# arguments <sequences> <steps> <seed>. The last line printed is
# {"passed": n, "of": sequences, "first_failure": "..."}.
import json, random, sys, tempfile, traceback
from pathlib import Path

from src.durable_queue import DurableQueue

SEQUENCES, STEPS, SEED = (int(value) for value in sys.argv[1:4])
REFUSALS = ('LeaseConflict', 'RevisionConflict')

def sequence(rng):
    temporary = tempfile.TemporaryDirectory()
    path = Path(temporary.name) / 'queue.jsonl'
    q = DurableQueue(path)
    now, ids = 0, []

    def refused(operation):
        """True when `operation` raised a named refusal and wrote nothing."""
        before = path.read_bytes()
        try:
            operation()
        except Exception as error:
            assert type(error).__name__ in REFUSALS, repr(error)
            assert path.read_bytes() == before, 'a refused call changed the journal'
            return True
        return False

    for step in range(STEPS):
        now += rng.randint(0, 4)
        job = rng.choice(ids) if ids else None
        state = q.get(job) if job else None
        revision = state['revision'] if state else None
        moved = []  # the jobs this step must move by exactly one revision
        action = rng.choice(['submit', 'submit', 'claim', 'claim', 'batch', 'fail', 'complete', 'cancel',
                             'reap', 'compact', 'stats', 'crash', 'reload', 'migrate'])
        before = {item['id']: item['revision'] for item in q.list_jobs()}
        if action == 'submit':
            key = rng.choice([None, None, f'key-{rng.randint(0, 3)}'])
            payload = {'key': key}
            new = q.submit(payload, key, now=now)
            if new in ids:
                assert key is not None
            else:
                ids.append(new); assert q.get(new)['revision'] == 1
        elif action == 'claim':
            claimed = q.claim(now=now, worker_id=rng.choice('ab'), lease_seconds=rng.randint(1, 6))
            moved = [claimed['id']] if claimed else []
        elif action == 'batch':
            moved = [item['id'] for item in q.claim_batch(now, rng.choice('ab'), rng.randint(0, 3), lease_seconds=rng.randint(1, 6))]
            assert len(set(moved)) == len(moved)
        elif action == 'fail' and state and state['status'] == 'running':
            worker = rng.choice('ab')
            stale = rng.random() < 0.2
            if not refused(lambda: q.fail(job, 'boom', now=now, worker_id=worker, base_delay=2, max_attempts=2,
                                          expected_revision=revision - 1 if stale else revision)):
                assert not stale, 'a stale revision was accepted'
                moved = [job]
        elif action == 'complete' and state and (state['status'] == 'running' or (state['status'], revision) == ('pending', 1)):
            worker = rng.choice('ab') if state['status'] == 'running' else None
            if not refused(lambda: q.complete(job, worker_id=worker) if worker else q.complete(job)):
                moved = [job]; assert q.get(job)['status'] == 'completed'
        elif action == 'cancel' and state:
            bytes_before = path.read_bytes()
            if q.cancel(job, 'stop'):
                assert state['status'] in ('pending', 'running'); moved = [job]
            else:
                assert state['status'] not in ('pending', 'running') and path.read_bytes() == bytes_before
        elif action == 'reap':
            moved = q.reap_expired(now)
        elif action == 'compact':
            expected = q.list_jobs(); q.compact()
            assert DurableQueue(path).list_jobs() == expected, 'compaction changed a job'
            assert len(path.read_text().splitlines()) <= len(expected) + 1
        elif action == 'stats':
            bytes_before = path.read_bytes(); stats = q.stats(now)
            assert path.read_bytes() == bytes_before and stats['total'] == len(ids)
            assert sum(stats[s] for s in ['pending', 'running', 'completed', 'failed', 'cancelled']) == len(ids)
            assert stats['leased_running'] + stats['expired_running'] == stats['running']
        elif action == 'crash' and ids:  # an empty journal has no valid event to keep
            expected = q.list_jobs()
            with path.open('ab') as stream: stream.write(b'{"type":"sub')
            q = DurableQueue(path)
            assert q.list_jobs() == expected, 'a truncated tail lost a job'
            if rng.random() < 0.5:
                assert q.repair_truncated_tail() is True and path.read_bytes().endswith(b'\n')
        elif action == 'reload':
            q = DurableQueue(path)
        elif action == 'migrate':
            expected = q.list_jobs()
            assert q.migrate() == 0 and q.list_jobs() == expected
        after = {item['id']: item['revision'] for item in q.list_jobs()}
        for item, value in before.items():
            assert after[item] == value + (item in moved), f'{action}: revision of a job moved by {after[item] - value}'
        assert DurableQueue(path).list_jobs() == q.list_jobs(), f'{action}: a reload differs from memory'

passed, first = 0, None
for index in range(SEQUENCES):
    try:
        sequence(random.Random(f'{SEED}:{index}')); passed += 1
    except BaseException:
        first = first or f'sequence {index}: ' + traceback.format_exc(limit=-1).strip().splitlines()[-1][:200]
print(json.dumps({'passed': passed, 'of': SEQUENCES, 'first_failure': first}))
