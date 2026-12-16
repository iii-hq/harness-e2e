# Capacity ramp

Setup: one 8-core load generator against the staging payments stub, the load
raised in steps of 1,000 requests per second, 10 minutes per step, keep-alive
on, TLS on, 200-byte JSON responses.

p99 latency at each step, in ms:

| Requests per second | Kestrel | Plover |
|--------------------:|--------:|-------:|
|               1,000 |    24.3 |   31.0 |
|               2,000 |    71.9 |   54.1 |
|               3,000 |   140.2 |   88.7 |

Highest step with a p99 under 60 ms: Kestrel 1,000, Plover 2,000.
