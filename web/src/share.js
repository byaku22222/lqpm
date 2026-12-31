// Pure helpers behind the registry's links, shareable selections and JSON
// manifests. No React, DOM or browser globals: node:test imports this file.

export const PROJECT_URL = 'https://github.com/byaku22222/lqpm'
// Keep share URLs in the same range as the desktop protocol (128 items).
export const MAX_SHARE_FILES = 128
export const MAX_SHARE_QUERY = 8000

const VERSION = /^\d+\.\d+\.\d+-\d+$/
const HASH = /^[a-f\d]{64}$/i
const SELECTOR = /^(\d+\.\d+\.\d+-\d+)@([a-f\d]{12})$/i

// Leave '/' and '@' readable in the query while still encoding '&', '=' and '#'.
const encode = (value) =>
  encodeURIComponent(value).replaceAll('%2F', '/').replaceAll('%40', '@')

export const sha12 = (build) => build.sha256.slice(0, 12).toLowerCase()

// Native assets are published under the same fixed Release tag as the DEB,
// but only for real amd64 builds with a native profile. Demo builds carry
// synthetic profiles and never own Release assets.
export function nativeLinks(build) {
  if (!build || build.demo === true || build.arch !== 'amd64') return null
  if (!Array.isArray(build.profiles?.native) || !build.profiles.native.length)
    return null
  if (typeof build.version !== 'string' || !VERSION.test(build.version))
    return null
  if (typeof build.sha256 !== 'string' || !HASH.test(build.sha256))
    return null
  const tag = `linuxqq-${build.version}-amd64-${sha12(build)}`
  const base = `${PROJECT_URL}/releases/download/${tag}`
  const name = `linuxqq_${build.version}_amd64_native`
  return {
    tag,
    bundle: { name: `${name}.tar.xz`, url: `${base}/${name}.tar.xz` },
    manifest: { name: `${name}.json`, url: `${base}/${name}.json` },
  }
}

export function shareSelector(build) {
  return `${build.version}@${sha12(build)}`
}

// Returns { build, files } where files are paths that exist in the shared
// build. Unknown versions, unknown paths and duplicates are ignored.
export function parseShare(search, builds = []) {
  const none = { build: null, files: [] }
  let params
  try {
    params =
      search instanceof URLSearchParams
        ? search
        : new URLSearchParams(String(search ?? ''))
  } catch {
    return none
  }
  const selector = params.get('v')
  if (!selector) return none
  const match = SELECTOR.exec(selector.trim())
  if (!match) return none
  const prefix = match[2].toLowerCase()
  const build = builds.find(
    (candidate) =>
      candidate &&
      candidate.version === match[1] &&
      typeof candidate.sha256 === 'string' &&
      candidate.sha256.slice(0, 12).toLowerCase() === prefix,
  )
  if (!build) return none
  const known = new Set((build.files ?? []).map((file) => file.path))
  const files = []
  const seen = new Set()
  for (const path of params.getAll('f')) {
    if (!known.has(path) || seen.has(path)) continue
    seen.add(path)
    files.push(path)
  }
  return { build, files }
}

// Serialise the selected version and checked paths. Paths that do not belong
// to the build are dropped; once the item or query limit is reached the
// remaining paths are counted in `omitted` instead of producing an unusable
// URL.
export function shareQuery(build, paths, limits = {}) {
  const empty = { query: '', included: [], omitted: 0 }
  if (
    !build ||
    typeof build.version !== 'string' ||
    typeof build.sha256 !== 'string'
  )
    return empty
  const maxFiles =
    Number.isInteger(limits.maxFiles) && limits.maxFiles > 0
      ? limits.maxFiles
      : MAX_SHARE_FILES
  const maxLength =
    Number.isInteger(limits.maxLength) && limits.maxLength > 0
      ? limits.maxLength
      : MAX_SHARE_QUERY
  const known = new Set((build.files ?? []).map((file) => file.path))
  const unique = []
  const seen = new Set()
  for (const path of paths ?? []) {
    if (typeof path !== 'string' || !known.has(path) || seen.has(path)) continue
    seen.add(path)
    unique.push(path)
  }
  let query = `v=${encode(shareSelector(build))}`
  if (query.length > maxLength) query = ''
  const included = []
  let omitted = 0
  for (const path of unique) {
    const part = `&f=${encode(path)}`
    if (
      !query ||
      included.length >= maxFiles ||
      query.length + part.length > maxLength
    ) {
      omitted += 1
      continue
    }
    query += part
    included.push(path)
  }
  return { query, included, omitted }
}

// Build a copyable URL from a base (usually window.location.href). The hash
// is dropped so the recipient lands at the top of the page.
export function shareLink(build, paths, base, limits) {
  const { query, included, omitted } = shareQuery(build, paths, limits)
  let href = ''
  try {
    const url = new URL(base)
    url.search = query ? `?${query}` : ''
    url.hash = ''
    href = url.href
  } catch {
    href = ''
  }
  return { href, query, included, omitted }
}

// Stable, deterministic manifest for the current export target. Files follow
// index order and unknown paths are ignored.
export function exportManifest(build, paths) {
  const wanted = new Set(paths ?? [])
  const files = (build?.files ?? [])
    .filter((file) => wanted.has(file.path))
    .map((file) => ({
      path: file.path,
      sha256: file.sha256,
      size: file.size,
      executable: file.executable,
    }))
  return {
    version: build?.version,
    arch: build?.arch,
    sha256: build?.sha256,
    files,
  }
}

export function manifestName(build) {
  return `linuxqq-${build.version}-${sha12(build)}-files.json`
}
