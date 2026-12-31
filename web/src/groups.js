// Named file groups persisted in localStorage. Storage is always injected so
// the pure helpers can be tested with a fake, and every access is guarded:
// unavailable or corrupt storage degrades to an empty list instead of throwing.

export const GROUPS_KEY = 'lqpm:groups'
export const MAX_GROUPS = 50
export const MAX_GROUP_FILES = 512
export const MAX_GROUP_NAME = 60

const VERSION = /^\d+\.\d+\.\d+-\d+$/
const HASH = /^[a-f\d]{64}$/i
const encoder = new TextEncoder()

// Mirror the index path rules so a corrupt group can never smuggle in paths
// the registry itself would reject.
export function validPath(path) {
  if (typeof path !== 'string' || !path) return false
  const length = encoder.encode(path).length
  if (!length || length > 4096) return false
  if (/[\\\p{Cc}\p{Cs}]/u.test(path)) return false
  return path
    .split('/')
    .every(
      (part) =>
        part &&
        part !== '.' &&
        part !== '..' &&
        encoder.encode(part).length <= 255,
    )
}

// Groups are { name, files, version?, sha256? }. `version`/`sha256` record the
// build a group was saved from; applying it still filters by the current
// build, so a group remains useful after switching versions.
export function sanitizeGroups(list) {
  if (!Array.isArray(list)) return []
  const groups = []
  const names = new Set()
  for (const item of list) {
    if (groups.length >= MAX_GROUPS) break
    if (!item || typeof item !== 'object' || Array.isArray(item)) continue
    const name = typeof item.name === 'string' ? item.name.trim() : ''
    if (
      !name ||
      name.length > MAX_GROUP_NAME ||
      names.has(name) ||
      /[\p{Cc}\p{Cs}]/u.test(name)
    )
      continue
    if (!Array.isArray(item.files)) continue
    const files = []
    const seen = new Set()
    for (const path of item.files) {
      if (files.length >= MAX_GROUP_FILES) break
      if (validPath(path) && !seen.has(path)) {
        seen.add(path)
        files.push(path)
      }
    }
    if (!files.length) continue
    const group = { name, files }
    if (typeof item.version === 'string' && VERSION.test(item.version))
      group.version = item.version
    if (typeof item.sha256 === 'string' && HASH.test(item.sha256))
      group.sha256 = item.sha256.toLowerCase()
    names.add(name)
    groups.push(group)
  }
  return groups
}

export function parseGroups(raw) {
  if (typeof raw !== 'string' || !raw.trim()) return []
  try {
    return sanitizeGroups(JSON.parse(raw))
  } catch {
    return []
  }
}

export function readGroups(storage) {
  try {
    if (!storage || typeof storage.getItem !== 'function') return []
    return parseGroups(storage.getItem(GROUPS_KEY))
  } catch {
    return []
  }
}

export function writeGroups(storage, groups) {
  try {
    if (!storage || typeof storage.setItem !== 'function') return false
    storage.setItem(GROUPS_KEY, JSON.stringify(sanitizeGroups(groups)))
    return true
  } catch {
    return false
  }
}

// Replace a same-named group in place (moving it to the end) and keep only the
// most recent MAX_GROUPS entries.
export function upsertGroup(groups, group) {
  const base = sanitizeGroups(groups)
  const clean = sanitizeGroups([group])[0]
  if (!clean) return base
  const next = base.filter((item) => item.name !== clean.name)
  next.push(clean)
  return next.slice(-MAX_GROUPS)
}

export function removeGroup(groups, name) {
  return sanitizeGroups(groups).filter((group) => group.name !== name)
}

export function getStorage() {
  try {
    return typeof localStorage === 'undefined' ? null : localStorage
  } catch {
    return null
  }
}
