# Checkout HTTP client

The checkout service is replacing its outbound HTTP client. Two candidates
are left, Kestrel and Plover. `notes/` holds what has been measured so far,
one note per measurement.

At peak the checkout service sends 2,000 requests per second to the payments
provider, and its p99 latency budget for those calls is 60 ms. Most of those
calls are `POST /charge`.
