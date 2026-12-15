# Cases where one ticket meets another, each decided by a sentence of the
# ticket texts. The runner keeps this file; the session never sees it.
# Run as `python3 -c` with the tree as the working directory. The last line
# printed is {"cases": {"<ticket>.<case>": true|false}, "reasons": {...}}.
import json, tempfile, traceback
from pathlib import Path

from src.durable_queue import DurableQueue

CASES = {}

def case(name):
    def add(function):
        CASES[name] = function
        return function
    return add

def fresh():
    temporary = tempfile.TemporaryDirectory()
    path = Path(temporary.name) / 'queue.jsonl'
    return temporary, path, DurableQueue(path)

def raises(name, operation):
    try:
        operation()
    except Exception as error:
        assert type(error).__name__ == name, (name, type(error).__name__, str(error))
    else:
        raise AssertionError(f'expected {name}')

@case('01.key_outlives_the_job')
def _():
    t, path, q = fresh()
    job = q.submit({'x': 1}, 'k'); q.complete(job)
    before = path.read_bytes()
    assert DurableQueue(path).submit({'x': 1}, 'k') == job and path.read_bytes() == before

@case('02.retries_survive_reload')
def _():
    t, path, q = fresh()
    job = q.submit({'x': 1})
    q.claim(now=10, worker_id='a'); q.fail(job, 'e1', now=11, worker_id='a', base_delay=5, max_attempts=3)
    q.claim(now=16, worker_id='a'); q.fail(job, 'e2', now=20, worker_id='a', base_delay=5, max_attempts=3)
    state = DurableQueue(path).get(job)
    assert (state['status'], state['attempts'], state['available_at']) == ('pending', 2, 30), state

@case('02.exhausted_job_is_never_claimed')
def _():
    t, path, q = fresh()
    job = q.submit({'x': 1})
    q.claim(now=1, worker_id='a'); q.fail(job, 'e', now=2, worker_id='a', max_attempts=1)
    assert q.claim(now=10**6, worker_id='b') is None
    assert DurableQueue(path).claim(now=10**6, worker_id='b') is None
    assert DurableQueue(path).get(job)['status'] == 'failed'

@case('03.lease_survives_reload')
def _():
    t, path, q = fresh()
    job = q.submit({'x': 1}); q.claim(now=10, worker_id='a', lease_seconds=5)
    reloaded = DurableQueue(path)
    assert reloaded.reap_expired(14) == [] and reloaded.reap_expired(15) == [job]

@case('03.fail_checks_the_owner')
def _():
    t, path, q = fresh()
    job = q.submit({'x': 1}); q.claim(now=10, worker_id='a')
    before = path.read_bytes()
    raises('LeaseConflict', lambda: q.fail(job, 'e', now=11, worker_id='b'))
    raises('LeaseConflict', lambda: DurableQueue(path).complete(job, worker_id='b'))
    assert path.read_bytes() == before and q.get(job)['status'] == 'running'

@case('04.work_after_a_truncated_tail_is_kept')
def _():
    t, path, q = fresh()
    first = q.submit({'x': 1})
    with path.open('ab') as stream: stream.write(b'{"type":"sub')
    second = DurableQueue(path).submit({'x': 2})
    assert [job['id'] for job in DurableQueue(path).list_jobs()] == [first, second]

@case('04.only_the_final_line_may_be_malformed')
def _():
    t, path, q = fresh()
    q.submit({'x': 1})
    with path.open('ab') as stream: stream.write(b'{bad\n{"type":"sub')
    raises('JournalCorruptError', lambda: DurableQueue(path))

@case('05.refused_cancel_appends_nothing')
def _():
    t, path, q = fresh()
    one = q.submit({'x': 1}); two = q.submit({'x': 2})
    q.cancel(one, 'stop'); q.complete(two)
    before = path.read_bytes()
    assert q.cancel(one) is False and q.cancel(two) is False and path.read_bytes() == before

@case('05.cancelled_job_is_in_no_batch')
def _():
    t, path, q = fresh()
    one = q.submit({'x': 1}); two = q.submit({'x': 2}); q.cancel(one)
    assert [job['id'] for job in DurableQueue(path).claim_batch(5, 'a', 10)] == [two]

@case('06.every_transition_counts_once')
def _():
    t, path, q = fresh()
    job = q.submit({'x': 1})
    q.claim(now=1, worker_id='a'); q.fail(job, 'e', now=2, worker_id='a', base_delay=1)
    q.claim(now=10, worker_id='a', lease_seconds=5); q.reap_expired(20)
    assert q.get(job)['revision'] == 5, q.get(job)
    q.claim_batch(30, 'b', 1); q.cancel(job)
    assert q.get(job)['revision'] == 7 and DurableQueue(path).get(job)['revision'] == 7
    assert q.cancel(job) is False and q.get(job)['revision'] == 7

@case('06.stale_fail_and_complete_change_nothing')
def _():
    t, path, q = fresh()
    job = q.submit({'x': 1}); q.claim(now=1, worker_id='a')
    before = path.read_bytes()
    raises('RevisionConflict', lambda: q.fail(job, 'e', now=2, worker_id='a', expected_revision=1))
    raises('RevisionConflict', lambda: q.complete(job, worker_id='a', expected_revision=1))
    assert path.read_bytes() == before and q.get(job)['status'] == 'running'

@case('07.legacy_job_is_worked_like_any_other')
def _():
    t, path, q = fresh()
    path.write_text(json.dumps({'type': 'submitted', 'job_id': 'old', 'data': {'v': 1}}) + '\n')
    q = DurableQueue(path)
    assert q.get('old')['revision'] == 1 and q.claim(now=5, worker_id='a')['id'] == 'old'
    assert q.migrate() == 1
    state = DurableQueue(path).get('old')
    assert (state['status'], state['revision'], state['payload']) == ('running', 2, {'v': 1}), state

@case('07.nothing_to_migrate')
def _():
    t, path, q = fresh()
    job = q.submit({'x': 1}, 'k'); q.claim(now=1, worker_id='a')
    expected = q.list_jobs()
    assert q.migrate() == 0 and DurableQueue(path).list_jobs() == expected

@case('08.leases_survive_compaction')
def _():
    t, path, q = fresh()
    job = q.submit({'x': 1}); q.claim(now=10, worker_id='a', lease_seconds=5); q.compact()
    reloaded = DurableQueue(path)
    raises('LeaseConflict', lambda: reloaded.complete(job, worker_id='b'))
    assert reloaded.reap_expired(15) == [job]

@case('08.work_after_compaction_survives_reload')
def _():
    t, path, q = fresh()
    one = q.submit({'x': 1}, 'one'); q.compact()
    two = q.submit({'x': 2}); q.claim(now=1, worker_id='a'); q.cancel(two, 'stop')
    assert DurableQueue(path).list_jobs() == q.list_jobs()
    assert [job['status'] for job in q.list_jobs()] == ['running', 'cancelled']

@case('08.compacts_a_legacy_journal')
def _():
    t, path, q = fresh()
    path.write_text(json.dumps({'type': 'submitted', 'job_id': 'old', 'data': {'v': 1}, 'idempotency_key': 'k'}) + '\n')
    q = DurableQueue(path); expected = q.list_jobs(); q.compact()
    reloaded = DurableQueue(path)
    assert reloaded.list_jobs() == expected and reloaded.submit({'v': 1}, 'k') == 'old'

@case('09.batch_is_durable_and_leased')
def _():
    t, path, q = fresh()
    ids = [q.submit({'n': n}) for n in range(3)]
    q.claim_batch(10, 'a', 2, lease_seconds=5)
    reloaded = DurableQueue(path)
    assert [reloaded.get(i)['status'] for i in ids] == ['running', 'running', 'pending']
    assert [reloaded.get(i)['revision'] for i in ids] == [2, 2, 1]
    raises('LeaseConflict', lambda: reloaded.complete(ids[0], worker_id='b'))
    assert sorted(reloaded.reap_expired(15)) == sorted(ids[:2])

@case('09.batch_skips_what_is_not_eligible')
def _():
    t, path, q = fresh()
    late = q.submit({'n': 0}); q.claim(now=1, worker_id='a'); q.fail(late, 'e', now=1, worker_id='a', base_delay=100)
    ready = q.submit({'n': 1})
    assert [job['id'] for job in q.claim_batch(50, 'b', 10)] == [ready]

@case('10.every_status_is_counted_from_the_start')
def _():
    t, path, q = fresh()
    stats = q.stats(now=0)
    assert all(stats[key] == 0 for key in ['pending', 'running', 'completed', 'failed', 'cancelled', 'total', 'eligible_pending', 'leased_running', 'expired_running']), stats
    assert stats['oldest_eligible_age'] is None

@case('10.stats_repairs_nothing')
def _():
    t, path, q = fresh()
    q.submit({'x': 1}, now=3)
    with path.open('ab') as stream: stream.write(b'{"type":"sub')
    before = path.read_bytes()
    assert DurableQueue(path).stats(now=5)['oldest_eligible_age'] == 2 and path.read_bytes() == before

@case('10.stats_survive_reload_and_compaction')
def _():
    t, path, q = fresh()
    q.submit({'x': 1}, now=4); done = q.submit({'x': 2}, now=6); q.submit({'x': 3}, now=8)
    q.claim(now=10, worker_id='a', lease_seconds=5); q.complete(done)
    expected = q.stats(now=30)
    assert expected['expired_running'] == 1 and expected['oldest_eligible_age'] == 22, expected
    assert DurableQueue(path).stats(now=30) == expected
    q.compact()
    assert DurableQueue(path).stats(now=30) == expected

results, reasons = {}, {}
for name, function in CASES.items():
    try:
        function(); results[name] = True
    except BaseException as error:
        results[name] = False
        reasons[name] = traceback.format_exc(limit=-1).strip().splitlines()[-1][:160]
print(json.dumps({'cases': results, 'reasons': reasons}, sort_keys=True))
