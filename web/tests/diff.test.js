import assert from 'node:assert/strict'
import test from 'node:test'
import { defaultComparison, diffBuilds } from '../src/diff.js'

const file = (path, char, size = 1, executable = false) => ({
  path,
  sha256: char.repeat(64),
  size,
  executable,
})
const base = {
  version: '3.2.35-54395',
  sha256: '1'.repeat(64),
  demo: false,
  files: [
    file('same', 'a'),
    file('changed', 'b'),
    file('removed', 'c'),
    file('resized', 'd', 5),
  ],
}
const compare = {
  version: '3.2.36-55723',
  sha256: '2'.repeat(64),
  demo: false,
  files: [
    file('same', 'a'),
    file('changed', 'e'),
    file('resized', 'd', 6),
    file('added', 'f'),
  ],
}

test('diff classifies added, removed, modified and unchanged files', () => {
  const diff = diffBuilds(base, compare)
  assert.deepEqual(diff.added.map((entry) => entry.path), ['added'])
  assert.deepEqual(diff.removed.map((entry) => entry.path), ['removed'])
  assert.deepEqual(diff.modified.map((entry) => entry.path), ['changed', 'resized'])
  assert.deepEqual(diff.unchanged.map((entry) => entry.path), ['same'])
  assert.deepEqual(diff.counts, {
    added: 1,
    removed: 1,
    modified: 2,
    unchanged: 1,
  })
  assert.equal(diff.modified[0].before.sha256, 'b'.repeat(64))
  assert.equal(diff.modified[0].after.sha256, 'e'.repeat(64))
  assert.equal(diff.modified[1].before.size, 5)
  assert.equal(diff.modified[1].after.size, 6)
  assert.equal(diff.removed[0].sha256, 'c'.repeat(64))
})

test('diff of identical builds is entirely unchanged', () => {
  const diff = diffBuilds(base, base)
  assert.deepEqual(diff.counts, {
    added: 0,
    removed: 0,
    modified: 0,
    unchanged: base.files.length,
  })
  assert.deepEqual(
    diff.unchanged.map((entry) => entry.path),
    base.files.map((entry) => entry.path),
  )
})

test('diff treats a same-size digest change as modified', () => {
  const next = {
    ...base,
    files: base.files.map((entry) =>
      entry.path === 'same' ? file('same', 'z', entry.size) : entry,
    ),
  }
  const diff = diffBuilds(base, next)
  assert.deepEqual(diff.modified.map((entry) => entry.path), ['same'])
  assert.equal(diff.counts.unchanged, base.files.length - 1)
})

test('diff tolerates builds without file lists', () => {
  assert.deepEqual(diffBuilds({}, {}).counts, {
    added: 0,
    removed: 0,
    modified: 0,
    unchanged: 0,
  })
  assert.deepEqual(diffBuilds(null, undefined).counts, {
    added: 0,
    removed: 0,
    modified: 0,
    unchanged: 0,
  })
  assert.deepEqual(
    diffBuilds({ files: base.files }, {}).removed.map((entry) => entry.path),
    base.files.map((entry) => entry.path),
  )
})

test('default comparison picks an adjacent build of the same kind', () => {
  const realNew = { version: '3.2.36-55723', sha256: '1'.repeat(64), demo: false }
  const realOld = { version: '3.2.35-54395', sha256: '2'.repeat(64), demo: false }
  const demo = { version: '3.2.36-55723', sha256: '3'.repeat(64), demo: true }
  const builds = [realNew, realOld, demo]
  assert.equal(defaultComparison(builds, realNew), realOld)
  assert.equal(defaultComparison(builds, realOld), realNew)
  assert.equal(defaultComparison(builds, demo), null)
  assert.equal(
    defaultComparison(builds, { ...realNew, sha256: 'f'.repeat(64) }),
    null,
  )
  assert.equal(defaultComparison([], realNew), null)
  assert.equal(defaultComparison(builds, null), null)
})
