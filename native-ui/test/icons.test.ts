/** Every icon the app names is one the catalogue has: a host draws an unknown name as a plain square. */
import { readdirSync, readFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { describe, expect, it } from 'vitest'

const require = createRequire(import.meta.url)
const catalog = JSON.parse(readFileSync(require.resolve('@iii-dev/native-ui/catalog.json'), 'utf8')) as {
  icons: { names: string[] }
}

function sources(dir: URL): { file: string; text: string }[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const url = new URL(entry.name + (entry.isDirectory() ? '/' : ''), dir)
    if (entry.isDirectory()) return sources(url)
    return /\.tsx?$/.test(entry.name) ? [{ file: url.pathname, text: readFileSync(url, 'utf8') }] : []
  })
}

// A string compared with (`x === 'passed'`) is a value, not an icon.
const QUOTED = /(===\s*|!==\s*)?'([a-z0-9-]+)'|(===\s*|!==\s*)?"([a-z0-9-]+)"/g
const quoted = (text: string) => [...text.matchAll(QUOTED)].flatMap((m) => (m[1] || m[3] ? [] : [m[2] ?? m[4]]))

/** `icon="x"`, `icon: 'x'`, `icon={a ? 'x' : 'y'}`, `leadingIcon`, `trailingIcon`, and the tables of icons by kind. */
function iconsIn(text: string): string[] {
  const named = [...text.matchAll(/[iI]con(?:=\{([^}]*)\}|="([^"]*)"|:\s*('[^']*'))/g)].flatMap((m) =>
    m[2] ? [m[2]] : quoted(m[1] ?? m[3] ?? ''),
  )
  const tables = [...text.matchAll(/(?:ICON|CHANGE_ICON)[^=]*=\s*\{([^}]*)\}/g)].flatMap((m) =>
    [...m[1].matchAll(/:\s*(?:\[\s*)?'([a-z0-9-]+)'/g)].map((x) => x[1]),
  )
  return [...named, ...tables]
}

describe('icons', () => {
  const used = sources(new URL('../src/', import.meta.url)).flatMap(({ file, text }) =>
    iconsIn(text).map((icon) => ({
      file: file.replace(/.*\/src\//, 'src/'),
      icon,
    })),
  )

  it('are all in the catalogue', () => {
    expect(new Set(used.map((u) => u.icon)).size).toBeGreaterThanOrEqual(20)
    expect(used.map((u) => u.icon)).toEqual(
      expect.arrayContaining(['git-compare', 'boxes', 'circle-dashed', 'loader-circle']),
    )
    expect(used.filter((u) => !catalog.icons.names.includes(u.icon))).toEqual([])
  })
})
