// Pure file-manifest comparison for the version diff panel. It only reads the
// two builds handed in by the caller, so comparing never downloads anything.

// Compare `compare` against `base`. Added files exist only in `compare`,
// removed files only in `base`; modified files keep their path but change
// SHA-256 or size. Lists follow index order (base order for removed files).
export function diffBuilds(base, compare) {
  const before = Array.isArray(base?.files) ? base.files : []
  const after = Array.isArray(compare?.files) ? compare.files : []
  const old = new Map(before.map((file) => [file.path, file]))
  const added = []
  const modified = []
  const unchanged = []
  const seen = new Set()
  for (const file of after) {
    seen.add(file.path)
    const previous = old.get(file.path)
    if (!previous) added.push(file)
    else if (
      previous.sha256 !== file.sha256 ||
      previous.size !== file.size
    )
      modified.push({ path: file.path, before: previous, after: file })
    else unchanged.push(file)
  }
  const removed = before.filter((file) => !seen.has(file.path))
  return {
    added,
    removed,
    modified,
    unchanged,
    counts: {
      added: added.length,
      removed: removed.length,
      modified: modified.length,
      unchanged: unchanged.length,
    },
  }
}

// The "other version" defaults to the adjacent build of the same kind
// (real builds never default to comparing against a synthetic demo build).
export function defaultComparison(builds, current) {
  if (!Array.isArray(builds) || !current) return null
  const same = builds.filter((build) => build.demo === current.demo)
  const index = same.findIndex((build) => build.sha256 === current.sha256)
  if (index < 0) return null
  return same[index + 1] ?? same[index - 1] ?? null
}
