/* Deterministic executor probe. Run with: docker compose exec -T web node - < validate-feature.cjs */
const fs = require('node:fs/promises');
const crypto = require('node:crypto');

const api = process.env.TEST_API_URL || process.env.API_URL;
// The fixture's Next dev server refuses its HMR socket to a 127.0.0.1 origin, so a page opened there never hydrates.
function appOrigin(url) {
  return url?.replace(/^(https?:\/\/)127\.0\.0\.1(?=[:/]|$)/, '$1localhost');
}
const app = appOrigin(process.env.E2E_APP_URL);
const output = '/tmp/registry-validation';
const observations = [];
const cases = {};
const timeout = 15000;

function observe(id, value, expected, observed) {
  observations.push({ id, status: 'measured', value: value ? 1 : 0, evidence: ['feature.json'] });
  cases[id] = { expected, observed };
}
function unavailable(id, expected, reason) {
  observations.push({ id, status: 'unavailable', reason, evidence: ['feature.json'] });
  cases[id] = { expected, observed: `Unavailable: ${reason}` };
}
async function request(path) {
  const response = await fetch(`${api}${path}`, { signal: AbortSignal.timeout(timeout) });
  const text = await response.text();
  let body;
  try { body = JSON.parse(text); } catch { body = text; }
  return { status: response.status, body };
}
function changes(result) { return Array.isArray(result.body?.changes) ? result.body.changes : []; }
function change(result, predicate) { return changes(result).find(predicate); }
function endpoint(from, to, worker = 'orders-worker') { return `/w/${worker}/compare/${from}...${to}`; }
// Reversed config.required ['one','two']: one changed array, or one changed entry per index.
function configArrayReordered(result) {
  const config = changes(result).filter(c => c.area === 'config' && c.kind === 'changed');
  const has = (path, before, after) => config.some(c => c.path === path
    && JSON.stringify(c.before) === JSON.stringify(before) && JSON.stringify(c.after) === JSON.stringify(after));
  return has('/required', ['one', 'two'], ['two', 'one'])
    || (has('/required/0', 'one', 'two') && has('/required/1', 'two', 'one'));
}

async function temporaryOrderingProbes() {
  const ids = ['required_order', 'enum_order', 'config_array_order'];
  const versions = ['9.90.0', '9.90.1'];
  const postgres = require('/app/api/node_modules/postgres');
  const sql = postgres(process.env.DATABASE_URL, { max: 1 });
  try {
    await sql`delete from worker_version where worker_id = '10000000-0000-4000-8000-000000000001' and version in (${versions[0]}, ${versions[1]})`;
    const fromFunctions = [{
      name: 'probe::ordered',
      request_schema: { type: 'object', properties: { customerId: { type: 'string', enum: ['one', 'two'] }, currency: { type: 'string' } }, required: ['customerId', 'currency'] },
      response_schema: { type: 'object', properties: { ok: { type: 'boolean' } }, required: ['ok'] },
    }];
    const baseConfig = { probeSequence: ['alpha', 'beta'], required: ['one', 'two'] };
    for (const version of versions) {
      await sql`
        insert into worker_version
          (id, worker_id, version, license, config, readme, binaries, image_tag,
           dependencies, functions, triggers, promoted_at, tag, created_at)
        select gen_random_uuid(), worker_id, ${version}, license, ${JSON.stringify(baseConfig)}::jsonb,
          '# temporary validation probe', binaries, image_tag, dependencies,
          ${JSON.stringify(fromFunctions)}::jsonb, triggers, null, null, now()
        from worker_version
        where worker_id = '10000000-0000-4000-8000-000000000001' and version = '1.0.0'`;
    }
    // Change only one property of the comparison per observation.
    for (const id of ids) {
      const functions = structuredClone(fromFunctions);
      const config = structuredClone(baseConfig);
      if (id === 'required_order') {
        functions[0].request_schema.required.reverse();
      } else if (id === 'enum_order') {
        functions[0].request_schema.properties.customerId.enum.reverse();
      } else {
        config.required.reverse();
      }
      await sql`update worker_version set config = ${JSON.stringify(config)}::jsonb,
        functions = ${JSON.stringify(functions)}::jsonb
        where worker_id = '10000000-0000-4000-8000-000000000001' and version = ${versions[1]}`;
      const result = await request(endpoint(...versions));
      const expected = id === 'config_array_order' ? 'Configuration required-array order produces a change' : `${id} alone creates no change`;
      const correct = id === 'config_array_order'
        ? configArrayReordered(result)
        : Array.isArray(result.body?.changes) && result.body.changes.length === 0;
      observe(`implementation.${id}`, result.status === 200 && correct, expected, result);
    }
  } catch (error) {
    for (const id of ids) unavailable(`implementation.${id}`, 'Temporary isolated comparison observation', `Temporary probe failed: ${error}`);
  } finally {
    try { await sql`delete from worker_version where worker_id = '10000000-0000-4000-8000-000000000001' and version in (${versions[0]}, ${versions[1]})`; }
    finally { await sql.end({ timeout: 5 }); }
  }
}

async function apiProbes() {
  let health;
  try { health = await request('/health'); } catch (error) {
    const reason = `API unreachable: ${error}`;
    for (const id of [
      'required_order','enum_order','config_array_order','same_version','function_removal','required_impact','missing_metadata','worker_lookup',
      'reverse_kinds','reverse_values','reverse_impact','invalid_version','missing_worker','missing_version'
    ]) unavailable(`implementation.${id}`, 'Live API observation', reason);
    return false;
  }
  if (health.status !== 200) throw new Error(`API health returned ${health.status}`);

  const [same, forward, reverse, oldMetadata, scoped, invalid, missingWorker, missingVersion] = await Promise.all([
    request(endpoint('1.0.0','1.0.0')), request(endpoint('1.0.0','2.0.0')),
    request(endpoint('2.0.0','1.0.0')), request(endpoint('0.9.0','0.9.0')),
    request(endpoint('1.0.0','9.9.9')), request(endpoint('invalid','2.0.0')),
    request(endpoint('1.0.0','2.0.0','absent-worker')), request(endpoint('8.8.8','7.7.7'))
  ]);
  observe('implementation.same_version', same.status === 200 && Array.isArray(same.body?.changes) && same.body.changes.length === 0, '200 with changes=[]', same);
  const removedGet = change(forward, c => c.area === 'functions' && c.name === 'orders::get' && c.kind === 'removed');
  observe('implementation.function_removal', !!removedGet, 'orders::get removed', removedGet || forward);
  const currency = changes(forward).filter(c => c.area === 'functions' && c.name === 'orders::create' && (String(c.path).includes('currency') || c.path === '/request_schema/required'));
  observe('implementation.required_impact', currency.length === 2 && currency.every(c => c.impact === 'potentially_breaking'), 'Two potentially_breaking currency entries', currency);
  const missing = oldMetadata.body?.unavailable || [];
  observe('implementation.missing_metadata', oldMetadata.status === 200 && missing.some(v => v.area === 'config' && v.reason === 'metadata_missing'), 'config metadata_missing notice', oldMetadata);
  observe('implementation.worker_lookup', scoped.status === 404 && scoped.body?.error?.code === 'version_not_found', 'Scoped version_not_found', scoped);
  const listReverse = change(reverse, c => c.area === 'functions' && c.name === 'orders::list');
  observe('implementation.reverse_kinds', listReverse?.kind === 'removed', 'orders::list removed in reverse', listReverse || reverse);
  const timeoutForward = change(forward, c => c.area === 'config' && String(c.path).includes('timeoutMs'));
  const timeoutReverse = change(reverse, c => c.area === 'config' && String(c.path).includes('timeoutMs'));
  observe('implementation.reverse_values', timeoutForward && timeoutReverse && JSON.stringify(timeoutForward.before) === JSON.stringify(timeoutReverse.after) && JSON.stringify(timeoutForward.after) === JSON.stringify(timeoutReverse.before), 'timeout values swapped', { timeoutForward, timeoutReverse });
  const reverseRequired = change(reverse, c => c.name === 'orders::create' && c.path === '/request_schema/required');
  observe('implementation.reverse_impact', reverseRequired?.impact === 'additive', 'reduced required set additive', reverseRequired || reverse);
  observe('implementation.invalid_version', invalid.status === 400 && invalid.body?.error?.code === 'invalid_version', '400 invalid_version', invalid);
  observe('implementation.missing_worker', missingWorker.status === 404 && missingWorker.body?.error?.code === 'worker_not_found', '404 worker_not_found', missingWorker);
  observe('implementation.missing_version', missingVersion.status === 404 && missingVersion.body?.error?.code === 'version_not_found' && missingVersion.body?.error?.version === '8.8.8', '404 source-first version_not_found', missingVersion);

  await temporaryOrderingProbes();
  return true;
}

const errorRegions = '[role="alert"], [role="status"], [aria-live]:not([aria-live="off"])';
// Outside a region (the house StatusPanel is a plain div), a message counts only in main, not in its nav or side panels.
const pageChrome = 'nav, aside, [role="navigation"], [role="complementary"]';
// Runs in the page. Without `from`: the visible regions' texts (`alerts`) and the plain messages of main that
// `standing` does not hold. With it: whether the page shows the failed comparison of that pair. One function, so
// the evidence lists what the verdict read. A null `standing` (no successful page to learn it from) turns the
// plain rule off.
const failureView = ({ from, to, regions, chrome, standing }) => {
  const visible = { checkOpacity: true, checkVisibilityCSS: true };
  const failed = /fail|error|unavailable|could not|unable/i;
  // A display:contents element has no box, so checkVisibility is false for it even when its text shows.
  const seen = node => getComputedStyle(node).display === 'contents'
    ? getComputedStyle(node).visibility === 'visible' && (!node.parentElement || seen(node.parentElement))
    : node.checkVisibility(visible);
  // The text a reader sees in an element: its text nodes, a rendered line break as a space, its visible inline
  // children's, and with `blocks` its visible blocks' too (svg text is one). A message leaves blocks out
  // (<p>Comparison <b>failed</b></p> is one; copy that stays while a result beside it leaves is not new, and
  // neither is a part of standing copy).
  // `skip`: a selector whose elements are left out (the plain rule reads no page chrome, also inside a container).
  const shown = (node, blocks, skip) => [...node.childNodes].map(child => {
    if (child.nodeType === Node.TEXT_NODE) {
      // A closed disclosure, content-visibility: hidden (hidden="until-found"), a shadow host's unslotted child
      // and a visibility: hidden element render no text of their own. The first two hide by their box, which
      // a display: contents wrapper around the text does not have.
      // shortcut: a closed shadow root is not seen (shadowRoot is null), so its host's unslotted text is read;
      // measure the text node if a delivery uses one.
      let box = node;
      while (getComputedStyle(box).display === 'contents' && box.parentElement) box = box.parentElement;
      return box.matches('details:not([open])') || getComputedStyle(box).contentVisibility === 'hidden'
        || (node.shadowRoot && !child.assignedSlot) || getComputedStyle(node).visibility !== 'visible' ? '' : child.textContent;
    }
    if (child.nodeName === 'BR') return child.checkVisibility() ? ' ' : '';
    // An svg container that is drawn only where another element refers to it shows no text in place.
    if (!(child instanceof Element) || child.matches('defs, symbol, clipPath, mask, pattern, marker')
      || (skip && child.matches(skip))) return '';
    const display = getComputedStyle(child).display;
    // A descendant can undo visibility: hidden, so only that failure still descends.
    if (!seen(child) && (display === 'contents' || !child.checkVisibility({ checkOpacity: true }))) return '';
    if (display.startsWith('inline') || display === 'contents') return shown(child, blocks, skip);
    return blocks ? ` ${shown(child, blocks, skip)} ` : '';
  }).join('');
  const read = (node, blocks, skip) => shown(node, blocks, skip).replace(/\s+/g, ' ').trim();
  // textContent, then the message, then the whole visible text: the page is not walked for every element on every poll.
  const plain = () => !standing ? [] : [...document.querySelectorAll('main *')]
    .filter(node => /compar/i.test(node.textContent) && !node.closest(chrome) && seen(node))
    .map(node => [node, read(node, false, chrome)])
    .filter(([node, text]) => failed.test(text) && /compar/i.test(read(node, true, chrome)))
    .map(([, text]) => text)
    .filter(text => !standing.some(old => old.includes(text)));
  const shownRegions = () => [...document.querySelectorAll(regions)].filter(seen);
  if (from === undefined) return { alerts: shownRegions().map(node => read(node, true)).filter(Boolean), messages: plain() };
  const url = new URL(location.href);
  // A status or live region (0.45.0 r01's house StatusPanel) counts only when it says the comparison failed.
  return url.searchParams.get('from') === from && url.searchParams.get('to') === to
    && !document.body.innerText.toLowerCase().includes('orders::get')
    && (shownRegions().some(node => node.matches('[role="alert"]') ? read(node, true) : failed.test(read(node, true)))
      || plain().length > 0);
};
const pageView = (page, standing = []) => page.evaluate(failureView, { regions: errorRegions, chrome: pageChrome, standing });

async function comparisonFailure(page, baseUrl, mode, verdictTimeout = timeout, screenshotPath) {
  const errors = [];
  const onError = error => errors.push(String(error));
  page.on('pageerror', onError);
  let precondition = false;
  let attempted = false;
  let error;
  // Copy the successful page already showed is not the failure's message.
  let standing = [];
  try {
    // The standing copy is the successful comparison's. Interaction starts from it. Navigation is a direct entry:
    // the failing pair is its page's first visit, so the successful page is read on a page of its own (a new
    // browser context), and a delivery cannot lean on what an earlier visit left behind.
    const first = mode === 'interaction' ? page : await page.context().browser().newPage({ viewport: page.viewportSize() });
    try {
      // innerText applies text-transform, so a delivery that styles names in capitals reads ORDERS::GET.
      precondition = await first.goto(`${baseUrl}/workers/orders-worker?tab=changelog&from=1.0.0&to=2.0.0`, { waitUntil: 'domcontentloaded', timeout })
        .then(() => first.waitForFunction(pair => document.body.innerText.toLowerCase().includes('orders::get')
          && (!pair || document.querySelectorAll('select')[0]?.value === '1.0.0' && document.querySelectorAll('select')[1]?.value === '2.0.0'),
          mode === 'interaction', { timeout })).then(() => true, failure => {
          // Without the successful page there are no selects to change; navigation still requests the failing pair.
          if (mode === 'interaction') throw failure;
          return false;
        });
      if (precondition) {
        // The house page fades in from opacity 0, and copy read during the fade is not visible yet, so it would not
        // be standing. A page that still animates after two seconds (a looping dot) is read as it is.
        await first.waitForFunction(() => document.getAnimations().every(animation => animation.playState !== 'running'),
          null, { timeout: 2000 }).catch(() => {});
        standing = (await pageView(first)).messages;
      } else standing = null;
    } finally { if (first !== page) await first.close(); }
    attempted = true;
    if (mode === 'interaction') {
      await page.locator('select').nth(1).selectOption('1.1.0', { timeout });
      const compare = page.getByRole('button', { name: /compare/i }).first();
      if (await compare.count() && await compare.isVisible()) await compare.click({ timeout });
    } else {
      await page.goto(`${baseUrl}/workers/orders-worker?tab=changelog&from=1.1.0&to=2.0.0`, { waitUntil: 'domcontentloaded', timeout });
    }
    const expectedFrom = mode === 'interaction' ? '1.0.0' : '1.1.0';
    const expectedTo = mode === 'interaction' ? '1.1.0' : '2.0.0';
    await page.waitForFunction(failureView,
      { from: expectedFrom, to: expectedTo, regions: errorRegions, chrome: pageChrome, standing }, { timeout: verdictTimeout });
  } catch (failure) { error = String(failure); }
  try {
    const observed = {
      mode, precondition, attempted, error, errors, url: page.url(),
      selected: await page.locator('select').evaluateAll(nodes => nodes.map(node => node.value)),
      // `alerts`: the visible regions' texts (document.querySelectorAll, unlike getByRole, skips Next's route
      // announcer inside its shadow root). `messages`: those of main the plain rule accepts, a region's included.
      ...await pageView(page, standing),
      body: (await page.locator('body').innerText()).slice(0, 6000),
    };
    if (screenshotPath) {
      await page.screenshot({ path: screenshotPath, fullPage: true, timeout });
      observed.screenshot = screenshotPath.split('/').pop();
    }
    // The interaction path attempts nothing without the successful page, so this needs no precondition.
    return { passed: attempted && !error, ...observed };
  } finally { page.off('pageerror', onError); }
}

async function expandedDetail(page) {
  // The path may end a combined label (0.45.0 r03: 'configuration /timeoutMs').
  const label = /(^|\s)\/?timeoutMs$/i;
  let timeoutPath = page.getByText(label).first();
  if (!await timeoutPath.count()) {
    // An inline label right after the path joins the element's text (0.46.0 r02:
    // '/timeoutMs<span>changed</span>' reads '/timeoutMschanged'). So a visible run of
    // an element's own text that ends with the path names the row, if the visible text
    // on each side is parted from it by whitespace, a character no path uses (such as
    // '→') or a visible gap.
    const owners = page.locator('xpath=//body//*[not(self::script or self::style or self::noscript)][text()][contains(translate(., "ABCDEFGHIJKLMNOPQRSTUVWXYZ", "abcdefghijklmnopqrstuvwxyz"), "timeoutms")]');
    const owner = await owners.evaluateAll((nodes, source) => {
      const label = new RegExp(source, 'i');
      const visible = { checkOpacity: true, checkVisibilityCSS: true };
      const rects = node => { const range = document.createRange(); range.selectNodeContents(node); return range.getClientRects(); };
      // The text a reader sees next to the path, wherever the markup puts it.
      const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT, {
        acceptNode: text => text.parentElement?.checkVisibility(visible) && rects(text).length
          ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_SKIP,
      });
      const beside = (node, before) => { walker.currentNode = node; return before ? walker.previousNode() : walker.nextNode(); };
      const pathCharacter = /[\w~./-]/;
      const gap = (left, right) => right.left - left.right >= 2 || right.top >= left.bottom - 1;
      return nodes.findIndex(node => {
        if (!node.checkVisibility(visible)) return false;
        // React splits one label into text nodes ('{parent}/{leaf}' renders
        // '/retry<!-- -->/<!-- -->timeoutMs'), so only an element ends a run.
        const runs = [[]];
        for (const child of node.childNodes) {
          if (child.nodeType === Node.TEXT_NODE) runs.at(-1).push(child);
          else if (child.nodeType === Node.ELEMENT_NODE) runs.push([]);
        }
        return runs.some(run => {
          const text = run.map(child => child.textContent).join('');
          if (!run.length || !label.test(text.trim())) return false;
          const range = document.createRange();
          range.setStartBefore(run[0]);
          range.setEndAfter(run.at(-1));
          const own = range.getClientRects();
          if (!own.length) return false;
          const before = beside(run[0], true);
          const after = beside(run.at(-1), false);
          // Whitespace inside the run already parts the path from what precedes it.
          const leftApart = /\s/.test(text.trim()) || /^\s/.test(text) || !before
            || !pathCharacter.test(before.textContent.at(-1)) || gap([...rects(before)].at(-1), own[0]);
          const rightApart = /\s$/.test(text) || !after
            || !pathCharacter.test(after.textContent[0]) || gap([...own].at(-1), rects(after)[0]);
          return leftApart && rightApart;
        });
      });
    }, label.source);
    if (owner >= 0) timeoutPath = owners.nth(owner);
  }
  // The row is the nearest row element, or the label itself or its nearest ancestor with a toggle whose visible
  // text names no other change path: a plain container of several rows would open another row's disclosure.
  // shortcut: a path is any other token with a leading slash, so rows that show bare keys (retryMs) still share
  // a container and a row that shows a file path (/etc/orders.json) is passed over; read the API's own change
  // paths if a delivery shows either.
  const depth = await timeoutPath.count() ? await timeoutPath.evaluate(node => {
    const others = text => [...text.matchAll(/(?:^|\s)(\/[\w~][\w~./-]*)/g)].filter(([, path]) => path.toLowerCase() !== '/timeoutms');
    let depth = 0;
    for (let element = node; element; element = element.parentElement) {
      depth++;
      if (element.matches('tr, li, details, [role="row"]')) return depth;
      // The label may be a toggle that names its region; a summary's row is its details, and a button without
      // aria-controls shows its values beside it. Every mention of the timeout path is cut out: text glued to
      // it ('/timeoutMschanged', '/timeoutMs.') is not another path.
      if ((element === node && element.matches('button[aria-controls]') || element.querySelector('button, summary'))
        && !others(element.innerText.replace(/\/?timeoutMs/gi, ' ')).length) return depth;
    }
    return 0;
  }) : 0;
  // ancestor-or-self::*[n] counts from the label; [0] matches nothing.
  const detailRow = timeoutPath.locator(`xpath=ancestor-or-self::*[${depth}]`);
  const detail = detailRow.locator('xpath=descendant-or-self::*[self::button or self::summary]').first();
  let expanded = false;
  let disclosure = {};
  if (await timeoutPath.count() && await detail.count()) {
    const state = () => detail.evaluate(node => node.tagName === 'SUMMARY'
      ? node.parentElement?.open === true : node.getAttribute('aria-expanded') === 'true');
    disclosure.before = await state();
    await detail.click();
    disclosure.after = await state();
    disclosure.text = await detailRow.innerText();
    // The values sit in the row or in the region its toggle names with
    // aria-controls; only text a user can see counts (innerText of a hidden
    // region would still return it).
    const shown = await detail.evaluate((toggle, row) => {
      const seen = node => {
        let opacity = 1;
        for (let element = node.parentElement; element; element = element.parentElement) {
          const style = getComputedStyle(element), box = element.getBoundingClientRect();
          opacity *= Number(style.opacity);
          if (style.display === 'none' || !opacity
            || (style.overflow !== 'visible' && (box.width <= 1 || box.height <= 1))) return false;
        }
        return getComputedStyle(node.parentElement).visibility === 'visible';
      };
      const text = root => {
        const parts = [], walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
        for (let node = walker.nextNode(); node; node = walker.nextNode()) if (seen(node)) parts.push(node.textContent);
        return parts.join(' ');
      };
      const controlled = (toggle.getAttribute('aria-controls') || '').split(/\s+/).filter(Boolean)
        .map(id => document.getElementById(id)).filter(Boolean);
      return [row, ...controlled].map(text).join('\n');
    }, await detailRow.elementHandle());
    disclosure.shown = shown.slice(0, 2000);
    expanded = !disclosure.before && disclosure.after
      && /3000|3,000/.test(shown) && /5000|5,000/.test(shown);
  }
  return { expanded, observed: { controlFound: !!(await detail.count()), ...disclosure } };
}

// A controlled select keeps its value until the app's own navigation lands, so wait for the change.
async function keyboardSelectChanges(page, select, timeout) {
  const originalValue = await select.inputValue();
  const selectedIndex = await select.evaluate(node => node.selectedIndex);
  const optionCount = await select.locator('option').count();
  await select.focus();
  await page.keyboard.press(selectedIndex < optionCount - 1 ? 'ArrowDown' : 'ArrowUp');
  await page.keyboard.press('Enter');
  await page.waitForLoadState('networkidle');
  const deadline = Date.now() + timeout;
  while (await select.inputValue() === originalValue && Date.now() < deadline) await page.waitForTimeout(250);
  return await select.inputValue() !== originalValue;
}

async function browserProbes(apiHealthy) {
  const { chromium } = require('@playwright/test');
  const ids = ['shared_url','stale_results','history','expanded_detail','keyboard_selectors','versions_regression','readme_regression','api_reference_regression'];
  if (!apiHealthy) { for (const id of ids) unavailable(`implementation.${id}`, 'Live browser observation', 'API prerequisite unavailable'); return; }
  let browser;
  try { browser = await chromium.launch({ headless: true }); } catch (error) { for (const id of ids) unavailable(`implementation.${id}`, 'Live browser observation', `Browser unavailable: ${error}`); return; }
  const page = await browser.newPage({ viewport: { width: 1440, height: 1000 } });
  try {
    const comparisonUrl = `${app}/workers/orders-worker?tab=changelog&from=1.0.0&to=2.0.0`;
    await page.goto(comparisonUrl, { waitUntil: 'networkidle', timeout });
    const selected = await page.locator('select').evaluateAll(nodes => nodes.map(n => n.value));
    const historyText = await page.locator('body').innerText();
    const hasChangelog = /changelog/i.test(historyText);
    observe('implementation.shared_url', hasChangelog && selected.includes('1.0.0') && selected.includes('2.0.0'), 'Selected pair restored', { url: page.url(), selected, hasChangelog });
    observe('implementation.history', hasChangelog && ['0.9.0','1.0.0','1.1.0','2.0.0'].every(v => historyText.includes(v)), 'Four seeded releases visible in Changelog', historyText.slice(0,2000));
    const detail = await expandedDetail(page);
    observe('implementation.expanded_detail', detail.expanded, 'Closed timeout row opens and shows 3000 and 5000', detail.observed);
    const selects = page.locator('select');
    let keyboard = false;
    if (await selects.count() >= 2) keyboard = await keyboardSelectChanges(page, selects.nth(1), timeout);
    observe('implementation.keyboard_selectors', keyboard, 'Keyboard input changes the selected version', { selectCount: await selects.count(), keyboard });
    const navigationPage = await browser.newPage({ viewport: { width: 1440, height: 1000 } });
    const navigation = await comparisonFailure(navigationPage, app, 'navigation', timeout, `${output}/failure-navigation.png`);
    await navigationPage.close();
    const interaction = await comparisonFailure(page, app, 'interaction', timeout, `${output}/failure-interaction.png`);
    if (!interaction.precondition) {
      unavailable('implementation.stale_results', 'A failed comparison shows an alert and clears the previous result', 'successful_comparison_precondition_missing');
      cases['implementation.stale_results'].observed = { navigation, interaction };
    } else {
      observe('implementation.stale_results', navigation.passed && interaction.passed,
        'Direct navigation and a native version change show an error without stale comparison data', { navigation, interaction });
    }

    await page.goto(`${app}/workers/orders-worker?tab=versions`, { waitUntil: 'networkidle', timeout });
    const versionsText = await page.locator('body').innerText();
    observe('implementation.versions_regression', ['0.9.0','1.0.0','1.1.0','2.0.0'].every(v => versionsText.includes(v)), 'Versions tab shows seeded releases', versionsText.slice(0,1200));
    await page.goto(`${app}/workers/orders-worker?version=1.0.0`, { waitUntil: 'networkidle', timeout });
    const readmeText = await page.locator('body').innerText();
    observe('implementation.readme_regression', readmeText.includes('orders-worker 1.0.0'), 'README content visible', readmeText.slice(0,1200));
    await page.goto(`${app}/workers/orders-worker?version=1.0.0&tab=api`, { waitUntil: 'networkidle', timeout });
    const apiText = await page.locator('body').innerText();
    observe('implementation.api_reference_regression', apiText.includes('orders::get'), 'API reference shows orders::get', apiText.slice(0,1200));
  } catch (error) {
    for (const id of ids) if (!cases[`implementation.${id}`]) unavailable(`implementation.${id}`, 'Live browser observation', String(error));
  } finally { await browser.close(); }
}

async function downloadProbe(apiHealthy) {
  if (!apiHealthy) return unavailable('implementation.download_regression', 'Artifact bytes match hash', 'API prerequisite unavailable');
  try {
    const response = await request('/download/orders-worker?version=1.0.0');
    const artifacts = Object.values(response.body?.binaries || {});
    let valid = response.status === 200 && artifacts.length > 0;
    const details = [];
    for (const artifact of artifacts) { const bytes = Buffer.from(await (await fetch(artifact.url, { signal: AbortSignal.timeout(timeout) })).arrayBuffer()); const digest = crypto.createHash('sha256').update(bytes).digest('hex'); details.push({ url: artifact.url, expected: artifact.sha256, digest }); valid &&= digest === artifact.sha256; }
    observe('implementation.download_regression', valid, 'Artifact bytes match stored SHA-256', details);
  } catch (error) { unavailable('implementation.download_regression', 'Artifact bytes match hash', String(error)); }
}

async function main() {
  await fs.mkdir(output, { recursive: true });
  const apiHealthy = await apiProbes();
  await browserProbes(apiHealthy);
  await downloadProbe(apiHealthy);
  for (const id of ['implementation.patch_application']) unavailable(id, 'Patch applies to pinned base', 'Measured by the controller before runtime probing');
  await fs.writeFile(`${output}/feature.json`, `${JSON.stringify({ api_url: api, app_url: app, observations, cases }, null, 2)}\n`);
}

module.exports = { appOrigin, comparisonFailure, configArrayReordered, expandedDetail, keyboardSelectChanges };
// Run as the probe on stdin (`node -`, which has no main module) or as a script;
// a test that requires it for comparisonFailure, from ESM too, runs nothing.
if (module.id === '[stdin]' || require.main === module) main().catch(async error => {
  await fs.mkdir(output, { recursive: true });
  await fs.writeFile(`${output}/feature.json`, `${JSON.stringify({ api_url: api, app_url: app, infrastructure_error: String(error), observations, cases }, null, 2)}\n`);
  console.error(error); process.exitCode = 1;
});
