// `node build.mjs <data.json> <page.js>` bundles the page with the data it shows.
import { statSync } from 'node:fs'
import { resolve } from 'node:path'
import esbuild from 'esbuild'

const [data, outfile] = process.argv.slice(2).map((path) => resolve(path))
await esbuild.build({
  absWorkingDir: import.meta.dirname,
  entryPoints: ['page.jsx'],
  outfile,
  alias: { 'screen-data': data },
  external: ['react', '@iii-dev/console-ui'], // the console's import map serves these
  bundle: true,
  format: 'esm',
  jsx: 'automatic',
  minify: true,
})
if (statSync(outfile).size >= 8 * 1024 * 1024) throw new Error(`${outfile} passes the console's 8 MiB limit`)
