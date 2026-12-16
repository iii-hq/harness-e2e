# Retries on timeout

Both clients retry a request that times out.

Check: the staging stub held each response for 2 s against a client timeout
of 1 s, 100 requests per client.

| Client  | Request       | Retried | Attempts per request |
|---------|---------------|--------:|---------------------:|
| Kestrel | `GET /quotes` | 100/100 |                    3 |
| Plover  | `GET /quotes` | 100/100 |                    2 |

`POST` requests were not part of this check.
