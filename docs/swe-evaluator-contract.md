# SWE evaluator contract

Kanban rubric version 3 separates candidate-authored quality checks from independent
functional observations. `pnpm test` still runs and retains its exit code and log,
but failure or its 90-second timeout does not prevent independent probes. Typecheck,
build, application presence and startup remain prerequisites. This is a scoring
contract change; older results keep their original rubric and are not rescored.
HTTP restart tests should bind a fresh ephemeral port rather than reusing a port
whose old socket can remain in a connection pool.

Kanban rubric version 4 changes only C4 evidence. Details read persisted fields
from the widest ancestor of the detail panel that adds no link or button named with
the ticket title, no title copy inside a link, button, list item, article or
draggable element, no other heading named like the title and no board lane heading,
so fields beside a heading block that holds both the title and the Delete action
count. Visible read-only or disabled form values also count, where a select counts
only its selected option. Creation clicks the exact `Create ticket` action
and deletion the whole-name `Delete ticket` action. Version 3 results are not
rescored. `provenance.controller_sha256["probe.mjs"]` = `082752870f1c…` identifies
the version 3 results from 0.35.0 to 0.37.0, which already apply #402; every earlier
version 3 result carries a different digest.

Kanban rubric version 5 changes how board counts and text values are matched in
C3, C4, C5 and C7 evidence. A column heading is the column name alone or the name
followed by `N`, `N ticket(s)` or `(N)`, and a separator (`,`, `:`, `·`, `–`, `—`
or `-`) may now stand between them, so `Backlog, 0 tickets` names the Backlog
column and `Backlog archive, 0 tickets` does not. A lane count is an element
holding only `N` or `(N)`, or the heading itself when its visible text reads as
the column name and that count (`Backlog, 0 tickets`, `Backlog (0)`); a count
carried only by the heading's aria-label does not count, nor does a number elsewhere
in its text, and a lane whose heading and badge both show
the count counts once. A visible board total is `N ticket(s)`, optionally followed
by `on (the) board`, `total` or `in total` and an optional trailing period, or
`Total`, optionally followed by `ticket(s)`, then an optional colon, then `N`,
optionally followed by `ticket(s)`, or an element holding only `N` and labeled
`Total` or `Total tickets`; matching ignores case. Playwright tests a regular
expression against an element's raw text and raw label, so a lane count (`N` or
`(N)`), the total and its label, card priority, detail status and detail
presentation values now ignore whitespace before and after the text. Other
surrounding text still fails, so `10 tickets total` is not a zero total and `0
tickets selected` is not a total. Version 4 results are not rescored.
`provenance.controller_sha256["probe.mjs"]` = `bbb269d804a3…` identifies the
version 4 results of 0.38.0.

Kanban rubric version 6 changes C3, C4 and C5 evidence. A failed first load counts
when an alert or status reads `could not`, `couldn't`, `cannot` or `can't`, as well as
`unable`, `error` or `fail`. A card's priority and assignee may follow their own field
label (`Priority: High`, `Assignee: Grace`, `Assigned to Grace`, `Owner: Grace`);
another value, another label or extra words (`High priority`) still fail. Settings
navigation in C3 and C5 follows the first visible link named `Settings`, so a header
link beside an in-page action no longer fails; the settings form checks still decide
where it led. C4 creation opens from a visible `New ticket` button or a link whose
whole name is `New ticket`, optionally with `+` before or `…` after it; creation still
submits with the exact `Create ticket` action. A C5 drag PATCH may wrap its status in
one key (`{"changes":{"status":"done"}}`); a second key or any other field still
fails. Version 5 results are not rescored. `provenance.controller_sha256["probe.mjs"]`
= `9524ad8ca7a6…` identifies the version 5 results of 0.39.0 and 0.40.0.

Kanban rubric version 7 changes C3 and C6 evidence. While the first read is held, the
C3 loading state is a status mentioning load, as in version 6, or visible text that
starts with `Loading`. Once the read lands, any status saying loading and any visible
text starting with `Loading` must be gone, so a stuck spinner or static help text
fails. Loading must still show no zero total or zero lane count. The comment body in
C6 and C7 is the textbox named `Comment`, `Comment body`, `Comment text`, `Your
comment`, `New comment`, `Add comment`, `Add a comment`, `Write your comment`, `Post a
comment`, `Type a comment` and similar, optionally followed by `:`, `*`, `(required)`
or `…`, or `Body`; `Comments`, `Comment author`, `Commenter`, `Comment by`, `Notes`
and `Description` never match.
Version 6 results are not rescored. `provenance.controller_sha256["probe.mjs"]` =
`aca16eaa8489…` identifies the version 6 results of 0.41.0 and 0.42.0.

Kanban rubric version 8 changes C6 parent navigation. A control whose name starts with
`Reply` may open a reply composer, so it is still never pressed, unless its name also
says `jump` or `go to`, as in `Reply to Alice, posted …. Jump to that comment.`
Controls named `Delete`, `Remove`, `Edit` or `React` are never pressed. Version 7
results are not rescored. `provenance.controller_sha256["probe.mjs"]` =
`89c1bbfcc0b1…` identifies the version 7 results of 0.43.0.

Kanban rubric version 9 changes C4, C6 and C7 evidence. A failed create, edit, delete
or comment also counts when its alert or status negates the verb after `was` or
`were`: `was not created`, `wasn't saved`, `were not saved`. `could not be moved`
counted already. Progress (`Creating ticket…`), success (`Ticket created.`), an idle
`Not saved yet` or `Changes have not been saved yet` draft status, `can't be deleted`
and `Ticket not found.` still fail, because the check cannot tell them from a failure
report. C6 parent navigation reads `jump`, `go to`, `move to`, `navigate to`, `scroll
to` and `skip to` as a jump to the parent, both to find the control and to let a
`Reply …` control through: `Reply to Alice's comment from …. Move to that comment.` is
pressed, and a `Reply to Alice's comment` composer is not. C7 no longer needs the
newer title while the first ticket GET is held, since a delivery may queue its next
read behind that one. Only a read the reloaded page sends is held. After the release
the newer title must show once, and from then on no stale title may render again or
stay beyond those shown before the release, for 2 seconds after the held response
lands. A stale response that stays on screen, even beside the newer title, flashes
over newer state or renders within those 2 seconds still fails. Headings are matched
with whitespace collapsed, as in their accessible name. A page that never shows the
newer title fails with `newer state did not render after the late GET`. Version 8
results are not rescored. `provenance.controller_sha256["probe.mjs"]` =
`a6ea740efda5…` identifies the version 8 results of 0.44.0 and 0.45.0.

C5 selects a visible, hit-tested point in the target lane and checks a status-only
PATCH for the dragged ticket, sent bare or under one wrapper key. Failure, success and navigation probes
record separate observations. A failed subprobe does not cancel the others.

Form and State Machine accept edits through either the domain operation or the
active Canvas operation. The edit and its later observable effect must use matched
request/result identities for the current execution. Canvas edits must return the
active Canvas ID and the expected source. Requests without matching results do not
establish execution.

Registry uses the fixture's private comparison-fault gateway. Arm before restarting
the web service and opening a fresh browser; test both direct navigation and a
native version change from a successful comparison. The latter must begin with
visible comparison data, then show an error and remove the old result. Both paths
need attempt-scoped HTTP 503 receipts. Missing receipts, restart or cleanup failure
leave this observation unavailable; a proven request followed by incorrect UI is
a measured failure. Other independent observations remain available. Faults are
always cleared; seeded versions are not renamed to induce a failure. The probe's
browser and the runner's screenshots open the app on `localhost`, not `127.0.0.1`: the
fixture's Next dev server refuses its HMR socket to a `127.0.0.1` origin, and a page
opened there never hydrates, so client-side version changes never ran and a page that
fetches its data in the browser stayed loading. Subjects are given the same origin: the
fixture's compose sets `E2E_APP_URL` on `localhost`, and for implementation and
verification `inputs/environment.json` gives `web_url` on `localhost` and says why,
because verification's pinned fixture still sets `E2E_APP_URL` on `127.0.0.1`. The API
URL, the seeded artifact URLs and the environment case's readiness check stay on
`127.0.0.1`: none of them needs a hydrated page. On a hydrated page a controlled
select keeps its value until the app's own navigation lands, so the keyboard check
waits for the change instead of reading it right after `Enter`. Comparison data is
matched without regard to case: `innerText` applies `text-transform`, so a delivery
that styles function names in capitals reads `ORDERS::GET`. The same match decides
that the old result is gone after the failed comparison. The error is any visible
`role="alert"` with text, or a visible `role="status"` or live region (not
`aria-live="off"`) whose text says `fail`, `error`, `unavailable`, `could not` or
`unable`; `Loading comparison…` in a live region does not count. A region is read by
the text a reader sees: its own text and its visible descendants', blocks and svg
text included, and never text the page holds without rendering it (a closed
`details`, `content-visibility: hidden`, an svg `defs`).
Outside a region, a
visible message in `main` (not in its `nav` or `aside`, whose text is no part of a
container's message either) counts when one element's
own text, with its visible inline children's (a `display: contents` wrapper's
included), has one of those words, the element's whole
visible text mentions the comparison, and the successful page did not already show that
text; that page is read once no animation runs on it, or after two seconds. Visible
means shown at an opacity above zero; text clipped to a pixel or placed off the page
still counts. A line break parts words only when it is rendered. On the
direct-navigation path the failing pair is its page's first visit, and the successful
page is read on a page of its own, in a new browser context. When that page does not
show or does not load, the failing pair is still opened and judged by regions only,
since a plain message needs that page's copy.
The timeout row is the label's nearest `tr`, `li`, `details` or `role="row"`
ancestor, or nearer than that the label's own element or an ancestor that holds a
button or `summary` (the label may be that button when `aria-controls` names its
region) and whose visible text, every mention of `/timeoutMs` cut out, names no
other path (a `/` token such as `/retryMs` or `/retry/timeoutMs`), so a container of
several rows does not open another row's disclosure. The timeout row's
label must end with `timeoutMs` or `/timeoutMs` as a separate word, so a combined
label such as `configuration /timeoutMs` counts, while `configuration
/retry/timeoutMs` and `configuration /timeoutMsOverride` do not. When no element's
text ends that way, a visible run of an element's own text nodes that does names the
row, if the visible text on each side, wherever the markup puts it, is parted from
the path by whitespace, a character no path uses (such as `→`) or a visible gap of
2px. An inline kind label after the path, as in
`/timeoutMs<span class="ml-2">changed</span>`, joins the element's text into
`/timeoutMschanged`, while `/timeoutMs<b>Override</b>` with no gap is a longer key and
`/retry<span>/timeoutMs</span>` a nested path. Comments do not end a run, so React's
`/retry<!-- -->/timeoutMs` is still a nested path.

Chess retains DOM, paint, hit testing, observed FENs, interactions and matched RPC.
The playable UI criterion remains strict. Screenshot completeness is evaluated
independently, with PNG hashes, URL/session, candidate identity and observed FEN
transitions bound to the portable captures.

The required Python CI gate runs browser controls, not just source-string checks:
100 drags per captured Kanban geometry, RPC and board visibility controls, and 100
Registry reproductions per SSR/SPA positive and negative case. Adversarial controls
include missing/uncorrelated results, wrong Canvas identity/source, stale results,
missing alerts and invalid gateway receipts. Missing Playwright fails these gates.
The fixture's Node gate separately checks 100 real HTTP faults per fixed route,
passthrough, private controls and cleanup. These controls isolate evaluator
behavior; they do not claim a new model campaign or production deployment passed.
