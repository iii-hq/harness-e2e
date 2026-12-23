import {
  Badge, Button, Input, PageHeader, PageShell, ShadcnTextarea, Tabs, TabsContent, TabsList, TabsTrigger,
} from '@iii-dev/console-ui'
import { useEffect, useId, useState } from 'react'
import { parse, View } from 'vega'
import DATA from 'screen-data'

const KNOWN = Object.keys(DATA.functions)
const REFRESH_MS = 5000
const TESTS_MS = 60 * 60 * 1000
const SCALAR = ['string', 'number', 'integer', 'boolean']
const COLUMN = { display: 'flex', flexDirection: 'column', gap: 12 }
const ROW = { display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: 8 }
const BOX = { ...COLUMN, padding: 16, border: '1px solid var(--color-edge)', borderRadius: 8 }
const MONO = { fontFamily: 'var(--font-mono)', fontSize: 13, overflowWrap: 'anywhere' }
const PRE = { ...MONO, margin: 0, maxHeight: 360, overflow: 'auto', whiteSpace: 'pre-wrap' }
const FAINT = { margin: 0, color: 'var(--color-ink-faint)' }

/** Who owns each known function, from the engine's two listings alone. */
function views(functions, workers, known) {
  const owner = new Map(functions.filter((f) => f.namespace === 'default').map((f) => [f.function_id, f.worker_name]))
  const names = [...new Set(known.filter((id) => owner.has(id)).map((id) => owner.get(id)))].sort()
  return {
    delivered: names.map((name) => ({
      name,
      runtime: workers.find((w) => w.name === name && w.namespace === 'default')?.runtime ?? 'unknown',
      ids: known.filter((id) => owner.get(id) === name),
    })),
    missing: known.filter((id) => !owner.has(id)),
  }
}

const requestOf = (id) => DATA.functions[id]
const isText = (schema) => schema.type === 'string'

function prefill(id) {
  const example = DATA.examples[id] ?? {}
  return Object.fromEntries(Object.entries(requestOf(id).properties).map(([name, schema]) => {
    const value = example[name]
    return [name, value === undefined ? '' : isText(schema) ? String(value) : JSON.stringify(value, null, 2)]
  }))
}

function payloadOf(id, form) {
  const { properties, required = [] } = requestOf(id)
  const payload = {}
  for (const [name, schema] of Object.entries(properties)) {
    if (form[name] === '' && !required.includes(name)) continue
    try {
      payload[name] = isText(schema) ? form[name] : JSON.parse(form[name])
    } catch {
      throw new Error(`${name}: not JSON`)
    }
  }
  return payload
}

/** The compiled charts anywhere in an answer. */
function charts(value) {
  if (value === null || typeof value !== 'object') return []
  if (typeof value.$schema === 'string' && value.$schema.includes('/schema/vega/')) return [value]
  return Object.values(value).flatMap(charts)
}

// This browser is outside the wall: a delivered chart must not make it fetch or link to anything. It is shown as an
// image, since a drawn view would write the chart's `cursor`, which may be a url(), into the page's style.
const LOADER = {
  load: async () => {
    throw new Error('a chart of the delivery loads nothing')
  },
  sanitize: async () => ({}), // no `href`: neither an image nor a link
}

function Chart({ spec }) {
  const [svg, setSvg] = useState(null)
  const [error, setError] = useState(null)
  useEffect(() => {
    let view
    let open = true
    async function draw() {
      setSvg(null)
      setError(null)
      try {
        view = new View(parse(spec), { renderer: 'none', loader: LOADER }).globalCursor(false)
        const drawn = await view.toSVG()
        if (open) setSvg(drawn)
      } catch (e) {
        if (open) setError(e.message)
      }
    }
    draw()
    return () => {
      open = false
      view?.finalize()
    }
  }, [spec])
  return (
    <div>
      {svg && (
        <div style={{ overflow: 'auto', background: '#fff' }}>
          <img alt="The chart of this answer" style={{ maxWidth: 'none' }}
            src={`data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`} />
        </div>
      )}
      {error && <p role="alert">The chart was not drawn: {error}</p>}
    </div>
  )
}

function Answer({ answer }) {
  if (answer === undefined) return null
  if (answer.running) return <p role="status" style={FAINT}>Running</p>
  if (answer.failed) return <p role="alert" style={{ ...MONO, margin: 0 }}>{answer.failed}</p>
  return (
    <div style={COLUMN}>
      {charts(answer.value).map((spec, n) => <Chart key={n} spec={spec} />)}
      <pre style={PRE}>{JSON.stringify(answer.value, null, 2)}</pre>
    </div>
  )
}

function Field({ name, schema, required, value, onChange }) {
  const id = useId()
  // From the first value, so that a field does not change its element while someone types in it.
  const [long] = useState(() => !SCALAR.includes(schema.type) || /\n|.{80}/.test(value))
  return (
    <div style={{ ...COLUMN, gap: 4 }}>
      <label htmlFor={id} style={MONO}>{name}{required ? '' : ' (optional)'}</label>
      {long
        ? <ShadcnTextarea id={id} value={value} onChange={(e) => onChange(e.target.value)}
            style={{ ...MONO, maxHeight: 240 }} />
        : <Input id={id} value={value} onChange={onChange} />}
    </div>
  )
}

function FunctionForm({ id, there, form, answer, onForm, onRun }) {
  const { properties, required = [] } = requestOf(id)
  return (
    <form style={BOX} aria-label={id} onSubmit={(e) => { e.preventDefault(); onRun(id) }}>
      <div style={ROW}>
        <strong style={MONO}>{id}</strong>
        {!there && <Badge variant="warn">missing</Badge>}
      </div>
      {Object.entries(properties).map(([name, schema]) => (
        <Field key={name} name={name} schema={schema} required={required.includes(name)} value={form[name]}
          onChange={(text) => onForm(id, { ...form, [name]: text })} />
      ))}
      <div><Button type="submit" variant="secondary" size="sm" disabled={!there || answer?.running}>Run</Button></div>
      <Answer answer={answer} />
    </form>
  )
}

function LookoutView({ host, onRequestClose }) {
  const [listing, setListing] = useState(null)
  const [listError, setListError] = useState(null)
  const [forms, setForms] = useState(() => Object.fromEntries(KNOWN.map((id) => [id, prefill(id)])))
  const [answers, setAnswers] = useState({})
  const [busy, setBusy] = useState(false)
  const [note, setNote] = useState('')

  useEffect(() => {
    let open = true
    let timer
    async function refresh() {
      try {
        const [{ functions }, { workers }] = await Promise.all([
          host.iii.call('engine::functions::list', {}), host.iii.call('engine::workers::list', {}),
        ])
        if (open) setListing(views(functions, workers, KNOWN))
        if (open) setListError(null)
      } catch (e) {
        if (open) setListError(e.message)
      }
      if (open) timer = setTimeout(refresh, REFRESH_MS)
    }
    refresh()
    return () => {
      open = false
      clearTimeout(timer)
    }
  }, [host])

  const { delivered, missing } = listing ?? { delivered: [], missing: KNOWN }
  const call = (id, payload) => host.iii.call(id, payload, { namespace: 'default' })

  async function run(id) {
    const show = (answer) => setAnswers((all) => ({ ...all, [id]: answer }))
    show({ running: true })
    try {
      show({ value: await call(id, payloadOf(id, forms[id])) })
    } catch (e) {
      show({ failed: e.message })
    }
  }

  async function whileBusy(work) {
    setBusy(true)
    try {
      await work()
    } catch (e) {
      setNote(e.message)
    }
    setBusy(false)
  }

  const runAll = (ids) => whileBusy(async () => {
    for (const id of ids) await run(id)
  })

  const loadSample = () => whileBusy(async () => {
    const count = { answered: 0, failed: 0, missing: 0 }
    const total = DATA.sample.reduce((sum, { steps }) => sum + steps.length, 0)
    const told = () => `${count.answered} answered, ${count.failed} failed, ${count.missing} missing, of ${total} calls`
    for (const { id: space, steps } of DATA.sample) {
      for (const step of steps) {
        if (missing.includes(step.function)) {
          count.missing += 1
          continue
        }
        try {
          await call(step.function, { ...step.payload, space })
          count.answered += 1
        } catch {
          count.failed += 1
        }
      }
      setNote(`Sample data: ${told()}`)
    }
    setNote(`Sample data loaded: ${told()}`)
  })

  const runTests = () => whileBusy(async () => {
    setNote('Public tests are running')
    const { passed, total, failed } = await host.iii.call('lookout-view::run-public-tests', {}, { timeoutMs: TESTS_MS })
    setNote(`Public tests: ${passed}/${total}${failed.length ? `, failed: ${failed.join(', ')}` : ''}`)
  })

  const formsOf = (ids) => ids.map((id) => (
    <FunctionForm key={id} id={id} there={!missing.includes(id)} form={forms[id]} answer={answers[id]}
      onForm={(name, form) => setForms((all) => ({ ...all, [name]: form }))} onRun={run} />
  ))

  return (
    <PageShell>
      <PageHeader title="Lookout delivery" onClose={onRequestClose} actions={(
        <>
          <Button variant="secondary" size="sm" disabled={busy || !listing} onClick={loadSample}>
            Load sample data
          </Button>
          <Button variant="secondary" size="sm" disabled={busy} onClick={runTests}>Run public tests</Button>
        </>
      )} />
      <div style={{ ...COLUMN, flex: 1, minHeight: 0, overflow: 'auto', padding: 16 }}>
        <p role="status" style={{ ...MONO, margin: 0 }}>{note}</p>
        {listError && <p role="alert">The engine did not list its workers: {listError}</p>}
        <Tabs defaultValue="workers">
          <TabsList variant="line" style={{ overflowX: 'auto' }}>
            <TabsTrigger value="workers" icon={false}>Workers</TabsTrigger>
            {delivered.map(({ name }) => (
              <TabsTrigger key={name} value={`worker:${name}`} icon={false}>{name}</TabsTrigger>
            ))}
            <TabsTrigger value="try" icon={false}>Try it</TabsTrigger>
          </TabsList>
          <TabsContent value="workers">
            <div style={{ ...COLUMN, paddingTop: 16 }}>
              {!listing && <p style={FAINT}>Waiting for the engine</p>}
              {listing && !delivered.length && <p style={FAINT}>No worker has registered a function yet</p>}
              {delivered.map(({ name, runtime, ids }) => (
                <section key={name} style={BOX} aria-label={name}>
                  <div style={ROW}>
                    <strong>{name}</strong>
                    <Badge>{runtime}</Badge>
                    <span style={FAINT}>{ids.length} of {KNOWN.length} functions</span>
                  </div>
                  <span style={MONO}>{ids.join(', ')}</span>
                </section>
              ))}
              {listing && missing.length > 0 && (
                <section style={BOX} aria-label="missing">
                  <div style={ROW}><Badge variant="warn">missing</Badge><span>{missing.length} functions</span></div>
                  <span style={MONO}>{missing.join(', ')}</span>
                </section>
              )}
            </div>
          </TabsContent>
          {delivered.map(({ name, ids }) => (
            <TabsContent key={name} value={`worker:${name}`}>
              <div style={{ ...COLUMN, paddingTop: 16 }}>
                <div>
                  <Button size="sm" disabled={busy} onClick={() => runAll(ids)}>Run all examples</Button>
                </div>
                {formsOf(ids)}
              </div>
            </TabsContent>
          ))}
          <TabsContent value="try"><div style={{ ...COLUMN, paddingTop: 16 }}>{formsOf(KNOWN)}</div></TabsContent>
        </Tabs>
      </div>
    </PageShell>
  )
}

export default function setup(host) {
  host.pages.register({
    id: 'lookout-view-main',
    title: 'Lookout',
    render: (props) => <LookoutView host={host} {...props} />,
  })
}
