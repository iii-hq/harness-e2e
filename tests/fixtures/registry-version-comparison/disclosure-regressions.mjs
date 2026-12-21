import assert from 'node:assert/strict';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const { expandedDetail } = require('./validate-feature.cjs');
const { chromium } = (await import(process.env.PLAYWRIGHT_MODULE_PATH)).default;

// One timeout change row whose toggle reveals before/after values, in the two
// valid layouts (values inside the row, or in the region the toggle controls)
// and in the ways a disclosure can look done without showing them.
const SR_ONLY = 'position:absolute;width:1px;height:1px;overflow:hidden;clip:rect(0 0 0 0)';
const values = (style = '', before = '3000', after = '5000') =>
  `<div>BEFORE v1.0.0 <span style="${style}">${before}</span></div><div>AFTER v2.0.0 <span style="${style}">${after}</span></div>`;
const page = ({ layout = 'sibling', inner = values(), open = false, flip = true, reveal = true }) => {
  const toggle = `<button type="button" aria-expanded="${open}" aria-controls="detail">show before and after</button>`;
  const region = `<div id="detail" role="region" ${open ? '' : 'hidden'}>${inner}</div>`;
  const row = `<span>configuration</span> <span>CHANGED</span> <span>/timeoutMs</span> ${toggle}`;
  const body = layout === 'nested'
    ? `<div class="row">${row}${region}</div>`
    : `<div class="change"><div class="row">${row}</div>${region}</div>`;
  return `<!doctype html><main>${body}</main><script>
    document.querySelector('button').addEventListener('click', event => {
      ${flip ? "event.currentTarget.setAttribute('aria-expanded', 'true'); event.currentTarget.textContent = 'hide values';" : ''}
      ${reveal ? "document.getElementById('detail').hidden = false;" : ''}
    });
  </script>`;
};
// 0.45.0 r03: a native disclosure whose one label span joins the area and the path.
const details = label => `<!doctype html><main><details><summary><span>review</span><span style="min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap">${label}</span><span>changed</span></summary><div><div><span>before</span><pre>3000</pre></div><div><span>after</span><pre>5000</pre></div></div></details></main>`;
// 0.46.0 r02: the kind label is an inline element right after the path, so the
// label span's text reads '/timeoutMschanged'.
const inlineKind = (path, style = '') => `<!doctype html><main><ul><li><details><summary><span aria-hidden="true">→</span><span style="${style}">${path}<span style="margin-left:8px">changed</span></span><span>~ review</span><span>show values</span></summary><div><div><p>before</p><pre><code>3000</code></pre></div><div><p>after</p><pre><code>5000</code></pre></div></div></details></li></ul></main>`;
// 0.56.0 k29-def-1: a div row whose own details/summary holds the values, below an unrelated panel button.
const divRowDetails = '<!doctype html><main><section><div><button type="button">reverse</button></div><div><div><div><span>timeoutMs</span><span>CHANGED</span><code>/timeoutMs</code></div><details><summary>view before / after</summary><div><div>before</div><pre><code>3000</code></pre><div>after</div><pre><code>5000</code></pre></div></details></div></div></section></main>';
// A plain container that holds another change's toggle is not the timeout's row; the timeout's own inner row is.
const toggles = "<script>document.querySelectorAll('button').forEach(b => b.onclick = () => { b.setAttribute('aria-expanded', 'true'); document.getElementById(b.getAttribute('aria-controls')).hidden = false; });</script>";
const otherDetails = '<!doctype html><main><div><code>/timeoutMs</code></div><div><details><summary>/retryMs</summary><p>3000 5000</p></details></div></main>';
const otherButton = `<!doctype html><main><div><code>/timeoutMs</code></div><div><code>/retryMs</code> <button aria-expanded="false" aria-controls="x">show</button><div id="x" hidden>3000 5000</div></div></main>${toggles}`;
const innerToggle = `<!doctype html><main><div><div><code>/timeoutMs</code> <button aria-expanded="false" aria-controls="t">show</button><div id="t" hidden>3000 5000</div></div><div><code>/retryMs</code></div></div></main>${toggles}`;
// The label's glued kind ('/timeoutMschanged') is not another path.
const gluedToggle = `<!doctype html><main><div><div><span>/timeoutMs<span style="margin-left:8px">changed</span></span> <button aria-expanded="false" aria-controls="g">show</button><div id="g" hidden>3000 5000</div></div><div><code>/retryMs</code></div></div></main>${toggles}`;
// The timeout's own row beside another change's, in a plain list or inside one list item for the area.
const shownValues = '<div id="t" hidden>3000 5000</div>';
const routeRow = '<div><code>/route~1name</code> <button aria-expanded="false" aria-controls="r">show</button><div id="r" hidden>orders orders/v2</div></div>';
const beside = row => `<!doctype html><main><div>${routeRow}${row}</div></main>${toggles}`;
const ownRow = head => `<div>${head}<button aria-expanded="false" aria-controls="t">show</button>${shownValues}</div>`;
const cases = {
  // A second mention of the path, glued to the next word or ending a sentence, is not another path.
  row_bare_key_first: [beside(ownRow('<span>timeoutMs</span> <code>/timeoutMs</code>')), true],
  row_caption_period: [beside(ownRow('<code>/timeoutMs</code> <span>Value at /timeoutMs.</span> ')), true],
  // The label's element may be the row itself, or the toggle.
  row_label_is_row: [beside(ownRow('/timeoutMs<span style="margin-left:8px">changed</span> ')), true],
  row_label_is_toggle: [`<!doctype html><main><section><button aria-expanded="false" aria-controls="r">/route~1name</button><div id="r" hidden>orders</div><button aria-expanded="false" aria-controls="t">/timeoutMs</button>${shownValues}</section></main>${toggles}`, true],
  // A summary that is the label opens its details; a button without aria-controls shows its values beside it.
  row_label_is_summary: ['<!doctype html><main><details><summary>/route~1name</summary><div>orders orders/v2</div></details><details><summary>/timeoutMs</summary><div>before 3000 after 5000</div></details></main>', true],
  row_label_is_plain_button: [`<!doctype html><main><div><button aria-expanded="false" onclick="this.setAttribute('aria-expanded', 'true'); this.nextElementSibling.hidden = false">/timeoutMs</button><div hidden>before 3000 after 5000</div></div></main>`, true],
  row_in_area_item: [`<!doctype html><main><ul><li><h3>Configuration</h3>${routeRow}${ownRow('<code>/timeoutMs</code> <span>Value at /timeoutMs.</span> ')}</li></ul></main>${toggles}`, true],
  row_other_details: [otherDetails, false],
  row_other_button: [otherButton, false],
  row_inner_toggle: [innerToggle, true],
  row_glued_kind: [gluedToggle, true],
  nested: [page({ layout: 'nested' }), true],
  div_row_inner_details: [divRowDetails, true],
  details_combined_label: [details('configuration /timeoutMs'), true],
  details_nested_path: [details('configuration /retry/timeoutMs'), false],
  details_longer_key: [details('configuration /timeoutMsOverride'), false],
  details_inline_kind: [inlineKind('/timeoutMs'), true],
  details_inline_nested_path: [inlineKind('/retry/timeoutMs'), false],
  details_inline_longer_key: [inlineKind('/timeoutMsOverride'), false],
  // React splits '{parent}/{leaf}' into text nodes; the label still reads as one word.
  details_inline_split_path: [inlineKind('/<!-- -->timeoutMs'), true],
  details_inline_split_nested_path: [inlineKind('/retry<!-- -->/<!-- -->timeoutMs'), false],
  details_inline_wbr_nested_path: [inlineKind('/retry<wbr>/timeoutMs'), false],
  details_inline_element_nested_path: [inlineKind('<span>/retry</span>/timeoutMs'), false],
  details_inline_glued_longer_key: [inlineKind('/timeoutMs<b>Override</b>'), false],
  details_split_suffix: [details('/timeoutMs<!-- --> (changed)'), false],
  details_inline_hidden_label: [inlineKind('/timeoutMs', 'display:none'), false],
  details_inline_invisible_label: [inlineKind('/timeoutMs', 'visibility:hidden'), false],
  details_inline_split_word: [inlineKind('/time<!-- -->outMs'), true],
  details_inline_hidden_separator: [inlineKind('/retry<span style="display:none">x</span>/timeoutMs'), false],
  details_inline_nested_owner: [inlineKind('/retry<span>/timeoutMs<span style="margin-left:8px">changed</span></span>'), false],
  // An invisible tooltip laid out right after the path does not glue a word to it.
  details_inline_invisible_neighbour: [inlineKind('/timeoutMs<span style="position:absolute;opacity:0">copy</span>'), true],
  controlled_sibling: [page({}), true],
  region_stays_hidden: [page({ reveal: false }), false],
  toggle_does_not_flip: [page({ flip: false }), false],
  already_open: [page({ open: true }), false],
  values_missing: [page({ inner: values('', 'n/a', 'n/a') }), false],
  values_display_none: [page({ inner: values('display:none') }), false],
  values_visibility_hidden: [page({ inner: values('visibility:hidden') }), false],
  values_transparent: [page({ inner: values('opacity:0') }), false],
  values_screen_reader_only: [page({ inner: values(SR_ONLY) }), false],
  nested_screen_reader_only: [page({ layout: 'nested', inner: values(SR_ONLY) }), false],
};

const browser = await chromium.launch({ headless: true, ...(process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH ? { executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH } : {}) });
const results = {};
try {
  for (const [name, [html, expected]] of Object.entries(cases)) {
    const tab = await browser.newPage({ viewport: { width: 1440, height: 1000 } });
    await tab.setContent(html);
    const { expanded, observed } = await expandedDetail(tab);
    results[name] = expanded;
    await tab.close();
    assert.equal(expanded, expected, `${name}: ${JSON.stringify(observed)}`);
  }
} finally {
  await browser.close();
  console.log(JSON.stringify({ disclosure: results }));
}
