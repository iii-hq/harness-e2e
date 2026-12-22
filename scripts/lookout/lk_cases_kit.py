"""What the case generators of every area share: the seeded dealer, a step, and the loop that draws distinct cases."""
import json
import random


class Dealer(random.Random):
    """The random draws of one area, and the decks its cases share."""

    def __init__(self, seed):
        super().__init__(seed)
        self.decks = {}

    def deal(self, pool, n):
        """`n` items of the pool, from a deck that is shuffled in again only when it runs out."""
        deck = self.decks.setdefault(str(pool), [])
        if len(deck) < n:
            rest = [item for item in pool if item not in deck]
            deck[:0] = self.sample(rest, len(rest))
        return [deck.pop() for _ in range(n)]


def step(function, **payload):
    return {"function": f"lookout::{function}", "payload": payload}


def whole(steps):
    """Every call with its whole payload: what tells apart cases that differ by their values alone."""
    return json.dumps([[s["function"], s["payload"]] for s in steps], sort_keys=True)


def draw(area, themes, shape, seed, n):
    """`n` cases of the area, no two of one `shape`: inputs only, the same ones for the same seed.

    `themes` is a sequence of `(theme, lib)`: `theme(dealer)` gives the steps of one case, and `lib` says that
    only the ready library is expected to answer it.
    """
    r, seen, cases, left, repeats = Dealer(f"{area} {seed}"), set(), [], [], 0
    while len(cases) < n:
        left = left or r.sample(themes, len(themes))
        theme, lib = left[-1]
        steps = theme(r)
        key = shape(steps)
        repeats = repeats + 1 if key in seen else 0
        if repeats == 100:
            raise RuntimeError(f"a theme of {area} makes no new case after {len(cases)}")
        if not repeats:
            seen.add(key)
            left.pop()
            cases.append({"id": f"{area}-{len(cases) + 1:04}", "lib": lib, "steps": steps})
    return cases
