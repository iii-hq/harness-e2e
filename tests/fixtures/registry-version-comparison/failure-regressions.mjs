import assert from 'node:assert/strict';
import http from 'node:http';
import { once } from 'node:events';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const { comparisonFailure } = require('./validate-feature.cjs');
const { chromium } = (await import(process.env.PLAYWRIGHT_MODULE_PATH)).default;
const requests = [];
const PLAIN = '<div><div style="border:1px solid red"><div style="text-transform:lowercase">could not load comparison</div><div>code: fixture_comparison_failure · comparison temporarily unavailable</div></div><div><button type="button">retry</button></div></div>';
// Copy a page shows with or without a failure: it must not count as the failure's message.
const HELP = '<p>Choose two versions to compare. If the comparison fails, an error is shown here.</p>';
// The same copy as the own text of the container that holds the results: when they leave, it is not new.
const SHARED = 'If the comparison fails, an error is shown here.';
// What the pages of the replay under way are served, whichever browser context asks.
const variant = { mode: 'ssr', negative: '', upper: false, path: 'navigation' };
const server = http.createServer(async (request, response) => {
  const url = new URL(request.url, 'http://fixture');
  if (url.pathname === '/workers/orders-worker') {
    url.pathname = `/${variant.mode}/workers/orders-worker`;
    if (variant.negative) url.searchParams.set('negative', variant.negative);
    if (variant.upper) url.searchParams.set('upper', '1');
    url.searchParams.set('path', variant.path);
  }
  if (url.pathname.startsWith('/w/')) {
    requests.push(url.pathname);
    response.writeHead(503, { 'content-type': 'application/json', 'cache-control': 'no-store' });
    response.end('{"error":{"code":"fixture_comparison_failure"}}');
    return;
  }
  const mode = url.pathname.split('/')[1];
  const negative = url.searchParams.get('negative') || '';
  const from = url.searchParams.get('from') || '1.0.0';
  const to = url.searchParams.get('to') || '2.0.0';
  const failing = from === '1.1.0' || to === '1.1.0';
  // The successful page does not load on the direct path: the failing pair is still opened.
  if (negative === 'bare-refused' && !failing && url.searchParams.get('path') === 'navigation') { request.socket.destroy(); return; }
  // A delivery may style function names in capitals; the page text then reads ORDERS::GET.
  const orders = url.searchParams.get('upper') ? '<p style="text-transform:uppercase">orders::get</p>' : '<p>orders::get</p>';
  const failure = {
    'missing-alert': '<p>Failed</p>',
    'no-error': '',
    // 0.45.0 r01: the house StatusPanel (no role) inside the changelog's polite live region.
    'live-status': '<div aria-live="polite"><div><div style="border:1px solid red"><div style="text-transform:lowercase">comparison failed</div><div>The comparison service is temporarily unavailable. Nothing is shown because the request failed.</div></div><div><button type="button">retry</button></div></div></div>',
    'role-status': '<p role="status">Could not compare these versions.</p>',
    'live-neutral': '<div aria-live="polite"><div role="status">Loading comparison…</div></div><div aria-live="polite">Comparing…</div>',
    'live-hidden': '<div aria-live="polite"><div hidden>comparison failed</div></div><div aria-live="polite" style="display:none">comparison failed</div>',
    'live-off': '<div aria-live="off">comparison failed</div>',
    'live-transparent': '<div role="status" style="opacity:0">comparison failed</div>',
    // A region counts by the text a reader sees, not by a transparent word inside it.
    'status-transparent-word': '<div role="status">Comparison <span style="opacity:0">failed</span></div>',
    'alert-transparent': '<div role="alert"><span style="opacity:0">Comparison unavailable</span></div>',
    // Only the region rule reads these: neither names the comparison.
    'alert-generic': '<p role="alert">Something went wrong (503). Try again.</p>',
    'status-generic': '<p role="status">Request failed (503).</p>',
    // 0.56.0 k42-kit-2 and k33-base-1: the house StatusPanel with no role or live region.
    'plain-message': PLAIN,
    'plain-stale': PLAIN,
    'plain-help': HELP,
    'plain-shared': `<section>${SHARED}<p>No changes to show.</p></section>`,
    'plain-transparent': '<p style="opacity:0">Comparison failed</p>',
    // One message over inline elements; the same copy with an inline result that left; help copy that mounts late.
    'plain-inline': '<p>Comparison <b>failed</b></p>',
    'plain-break': '<p>Could<br>not load comparison</p>',
    'plain-inline-hidden': '<p>Comparison <span style="opacity:0">failed</span> <span style="visibility:hidden">error</span></p>',
    // A hidden line break parts no words ('Couldnot'); a display:contents wrapper has no box but shows its text.
    'plain-hidden-break': '<p>Could<br style="display:none">not load comparison</p>',
    'plain-contents': '<p>Comparison <span style="display:contents">failed</span></p>',
    // Text the page holds but does not render: a closed disclosure's own text, content-visibility: hidden.
    'plain-closed-details': '<details><summary>Details</summary>Could not load comparison</details>',
    'status-unrendered': '<div role="status"><div style="content-visibility:hidden">Comparison failed</div></div>',
    'plain-closed-contents': '<details><summary>Details</summary><span style="display:contents">Could not load comparison</span></details>',
    'status-svg-defs': '<div role="status"><svg width="300" height="30"><defs><text y="20">Request failed</text></defs></svg></div>',
    // Text a reader does see: svg text, and a visible child of a visibility: hidden wrapper.
    'status-svg': '<div role="status"><svg width="300" height="30"><text x="0" y="20">Request failed</text></svg></div>',
    'status-inner-visible': '<div role="status"><div style="visibility:hidden"><span style="visibility:visible">Request failed (503).</span></div></div>',
    // The successful page does not show on the navigation path: only a region can then count.
    'bare-baseline': '<p role="alert">Comparison unavailable</p>',
    'bare-baseline-plain': PLAIN,
    'plain-inline-shared': `<p>${SHARED} <span></span></p>`,
    'plain-late-help': HELP,
    'plain-fade-help': HELP,
    'chrome-only': '<nav><a href="#">comparison failed? read the guide</a></nav><aside>comparison unavailable for unpublished versions</aside>',
    // Chrome that sits inline in a container is not the container's message.
    'chrome-inline': '<div><nav style="display:inline">Comparison failed</nav></div>',
  }[negative] ?? '<p role="alert">Comparison unavailable</p>';
  let result = negative.startsWith('bare-baseline') && url.searchParams.get('path') === 'navigation' ? '<p>No comparison yet.</p>'
    : negative === 'plain-shared' ? `<section>${SHARED}${orders}</section>`
    : negative === 'plain-inline-shared' ? `<p>${SHARED} <span>orders::get</span></p>`
    : orders + (['plain-help', 'plain-late-help', 'plain-fade-help'].includes(negative) ? HELP : '');
  // The successful page mounts after its load event, as a client-rendered page does.
  const late = negative === 'plain-late-help' && !failing;
  // The house page fades in from opacity 0; the delay holds it there long enough to be read on a reused page.
  const fade = negative === 'plain-fade-help' && !failing ? ' style="animation:fade 180ms 150ms both"' : '';
  if (mode === 'ssr' && failing) {
    const fault = await fetch(`http://127.0.0.1:${server.address().port}/w/orders-worker/compare/${from}...${to}`);
    assert.equal(fault.status, 503);
    result = failure;
    if (negative.endsWith('stale')) result += orders;
  }
  response.setHeader('content-type', 'text/html');
  response.end(`<!doctype html><select id="from">${['1.0.0','1.1.0','2.0.0'].map(v => `<option ${v === from ? 'selected' : ''}>${v}</option>`).join('')}</select><select id="to">${['1.0.0','1.1.0','2.0.0'].map(v => `<option ${v === to ? 'selected' : ''}>${v}</option>`).join('')}</select><style>@keyframes fade { from { opacity: 0 } }</style><main${fade}>${late ? '' : result}</main>${negative === 'chrome-only' ? '<footer>report a comparison error</footer>' : ''}<script>
    const negative = ${JSON.stringify(negative)};
    const mode = ${JSON.stringify(mode)};
    if (${late}) setTimeout(() => { document.querySelector('main').innerHTML = ${JSON.stringify(result)}; }, 300);
    async function compare() {
      const url = new URL(location.href);
      url.searchParams.set('from', document.querySelector('#from').value);
      url.searchParams.set('to', document.querySelector('#to').value);
      if (mode === 'ssr') { location.href = url; return; }
      history.pushState({}, '', url);
      const response = await fetch('/w/orders-worker/compare/' + url.searchParams.get('from') + '...' + url.searchParams.get('to'));
      if (!response.ok) document.querySelector('main').innerHTML = (negative.endsWith('stale') || window.restored ? ${JSON.stringify(orders)} : '') + ${JSON.stringify(failure)};
    }
    document.querySelector('#to').onchange = compare;
    // A page that restores the result its browser context saw last: it passes only when the direct path's failing
    // pair is the first visit of its context.
    if (negative === 'persisted-result' && ${JSON.stringify(url.searchParams.get('path'))} === 'navigation') {
      if (!${failing}) localStorage.setItem('persisted', '1');
      else if (localStorage.getItem('persisted')) {
        window.restored = true;
        if (mode === 'ssr') document.querySelector('main').insertAdjacentHTML('beforeend', ${JSON.stringify(orders)});
      }
    }
    if (mode === 'spa' && ${failing}) compare();
  </script>`);
});
server.listen(0, '127.0.0.1');
await once(server, 'listening');
const browser = await chromium.launch({ headless: true, ...(process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH ? { executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH } : {}) });
const summary = {};
const uppercase = {};
const live = {};
const plain = {};
const bare = {};
try {
  for (const mode of ['ssr', 'spa']) {
    const page = await browser.newPage();
    for (const [upper, negative, replays, tally, passes = !negative, navigates = passes] of [
      [false, '', 100, summary], [false, 'stale', 100, summary], [false, 'missing-alert', 100, summary],
      [true, '', 10, uppercase], [true, 'stale', 10, uppercase],
      [false, 'live-status', 10, live, true], [false, 'role-status', 10, live, true], [false, 'no-error', 10, live],
      [false, 'live-neutral', 10, live], [false, 'live-hidden', 10, live], [false, 'live-off', 10, live, true],
      [false, 'live-transparent', 10, live], [false, 'alert-generic', 10, live, true], [false, 'status-generic', 10, live, true],
      [false, 'plain-message', 10, plain, true], [false, 'plain-stale', 10, plain], [false, 'plain-help', 10, plain], [false, 'chrome-only', 10, plain],
      [false, 'plain-shared', 10, plain], [false, 'plain-transparent', 10, plain],
      [false, 'plain-inline', 10, plain, true], [false, 'plain-inline-shared', 10, plain], [false, 'plain-late-help', 10, plain],
      [false, 'plain-fade-help', 10, plain], [false, 'plain-break', 10, plain, true], [false, 'plain-inline-hidden', 10, plain],
      [false, 'status-transparent-word', 10, live], [false, 'alert-transparent', 10, live],
      [false, 'plain-hidden-break', 10, plain], [false, 'plain-contents', 10, plain, true],
      [false, 'plain-closed-details', 10, plain], [false, 'status-unrendered', 10, live],
      [false, 'plain-closed-contents', 10, plain], [false, 'status-svg-defs', 10, live], [false, 'chrome-inline', 10, plain],
      [false, 'status-svg', 10, live, true], [false, 'status-inner-visible', 10, live, true],
      [false, 'persisted-result', 10, live, true],
      // The navigation path waits the probe's full timeout for the successful page, so one replay each.
      [false, 'bare-baseline', 1, bare, true], [false, 'bare-baseline-plain', 1, bare, true, false],
      [false, 'bare-refused', 1, bare, true],
    ]) {
      const key = `${mode}:${negative || 'correct'}`;
      tally[key] = 0;
      Object.assign(variant, { mode, negative, upper });
      for (let replay = 0; replay < replays; replay++) {
        for (const path of ['navigation', 'interaction']) {
          variant.path = path;
          const expected = path === 'navigation' ? navigates : passes;
          const sent = requests.length;
          const result = await comparisonFailure(page, `http://127.0.0.1:${server.address().port}`, path, expected ? 3000 : 150);
          const bareNavigation = tally === bare && path === 'navigation';
          assert.equal(result.precondition, !bareNavigation, JSON.stringify(result));
          assert.equal(result.attempted, true, JSON.stringify(result));
          assert.equal(result.passed, expected, `${key} ${JSON.stringify(result)}`);
          if (bareNavigation && expected) assert(requests.slice(sent).some(path => path.endsWith('1.1.0...2.0.0')), JSON.stringify(result));
        }
        tally[key]++;
      }
    }
    await page.close();
  }
  assert(requests.some(path => path.endsWith('1.1.0...2.0.0')));
  assert(requests.some(path => path.endsWith('1.0.0...1.1.0')));
  console.log(JSON.stringify({ replays: summary, uppercase, live, plain, bare, actual503Responses: requests.length }));
} finally {
  await browser.close();
  server.closeAllConnections();
  await new Promise(resolve => server.close(resolve));
}
