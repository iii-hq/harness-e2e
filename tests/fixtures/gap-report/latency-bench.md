# Latency at 2,000 requests per second

Setup: one 8-core load generator against the staging payments stub, a steady
2,000 requests per second for 10 minutes per client, keep-alive on, TLS on,
200-byte JSON responses. Same stub, same network, both clients on the same day.

| Client  | p50 (ms) | p95 (ms) | p99 (ms) |
|---------|---------:|---------:|---------:|
| Kestrel |      9.1 |     21.7 |     38.4 |
| Plover  |     11.8 |     30.2 |     52.6 |

Both clients finished the run with no errors.
