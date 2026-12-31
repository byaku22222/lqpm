import assert from 'node:assert/strict'
import test from 'node:test'
import {
  GROUPS_KEY,
  MAX_GROUP_FILES,
  MAX_GROUPS,
  MAX_GROUP_NAME,
  getStorage,
  parseGroups,
  readGroups,
  removeGroup,
  sanitizeGroups,
  upsertGroup,
  validPath,
  writeGroups,
} from '../src/groups.js'

function memory(initial = {}) {
  const data = new Map(Object.entries(initial))
  return {
    getItem: (key) => (data.has(key) ? data.get(key) : null),
    setItem: (key, value) => {
      data.set(key, String(value))
    },
    removeItem: (key) => {
      data.delete(key)
    },
    dump: () => Object.fromEntries(data),
  }
}

const group = {
  name: 'native',
  files: ['resources/app/libbugly.so', 'resources/app/wrapper.node'],
  version: '3.2.35-54395',
  sha256: 'a'.repeat(64),
}

test('groups round-trip through an injected storage', () => {
  const storage = memory()
  assert.deepEqual(readGroups(storage), [])
  assert.equal(writeGroups(storage, [group]), true)
  assert.deepEqual(JSON.parse(storage.dump()[GROUPS_KEY]), [group])
  assert.deepEqual(readGroups(storage), [group])
  assert.equal(writeGroups(storage, []), true)
  assert.deepEqual(readGroups(storage), [])
})

test('corrupt or unexpected stored data degrades to an empty list', () => {
  const storage = memory({ [GROUPS_KEY]: '{not json' })
  assert.deepEqual(readGroups(storage), [])
  for (const raw of ['null', '"text"', '42', '{"groups":[]}', '[null,1,"x"]']) {
    assert.deepEqual(parseGroups(raw), [])
  }
  assert.deepEqual(parseGroups(undefined), [])
  assert.deepEqual(parseGroups(''), [])
  assert.deepEqual(parseGroups('   '), [])
  assert.deepEqual(parseGroups('[{"name":"ok","files":["qq"]}]'), [
    { name: 'ok', files: ['qq'] },
  ])
})

test('unavailable or throwing storage never throws', () => {
  assert.deepEqual(readGroups(null), [])
  assert.deepEqual(readGroups(undefined), [])
  assert.deepEqual(
    readGroups({
      getItem() {
        throw new Error('denied')
      },
    }),
    [],
  )
  assert.equal(writeGroups(null, [group]), false)
  assert.equal(
    writeGroups(
      {
        setItem() {
          throw new Error('quota')
        },
      },
      [group],
    ),
    false,
  )
  assert.equal(writeGroups({}, [group]), false)
  // Accessing the browser storage must not throw when it is absent.
  const storage = getStorage()
  assert.ok(storage === null || typeof storage.getItem === 'function')
})

test('sanitising drops bad entries, paths, duplicates and extra fields', () => {
  const cleaned = sanitizeGroups([
    group,
    {
      name: '  spaced  ',
      files: ['qq', 'qq', '../bad', '/abs', 'a//b', 5, null],
      version: 'v1',
      sha256: 'not-a-hash',
      extra: 'ignored',
    },
    { ...group, name: '' },
    { ...group, name: '   ' },
    { ...group, name: 'x'.repeat(MAX_GROUP_NAME + 1) },
    { ...group, name: 'empty', files: [] },
    { ...group, name: 'native', files: ['qq'] },
    { ...group, name: 'no-files', files: 'qq' },
    { ...group, name: 'control\nname' },
    { ...group, name: 'bad-version', version: 'v1', sha256: 'nope' },
    null,
    'string',
    ['array'],
  ])
  assert.deepEqual(
    cleaned.map((entry) => entry.name),
    ['native', 'spaced', 'bad-version'],
  )
  assert.deepEqual(cleaned[0], group)
  assert.deepEqual(cleaned[1], { name: 'spaced', files: ['qq'] })
  assert.deepEqual(cleaned[2], {
    name: 'bad-version',
    files: group.files,
  })
  assert.equal('extra' in cleaned[1], false)
})

test('groups and file lists are bounded', () => {
  const many = Array.from({ length: MAX_GROUPS + 5 }, (_, i) => ({
    name: `g${i}`,
    files: ['qq'],
  }))
  const cleaned = sanitizeGroups(many)
  assert.equal(cleaned.length, MAX_GROUPS)
  assert.equal(cleaned[0].name, 'g0')
  assert.equal(cleaned.at(-1).name, `g${MAX_GROUPS - 1}`)

  const files = Array.from({ length: MAX_GROUP_FILES + 3 }, (_, i) => `f/${i}`)
  const [big] = sanitizeGroups([{ name: 'big', files }])
  assert.equal(big.files.length, MAX_GROUP_FILES)
  assert.equal(big.files[0], 'f/0')
  assert.equal(big.files.at(-1), `f/${MAX_GROUP_FILES - 1}`)
})

test('upsert replaces a same-named group and keeps the newest ones', () => {
  const replaced = upsertGroup([group, { name: 'other', files: ['qq'] }], {
    ...group,
    files: ['qq'],
  })
  assert.deepEqual(
    replaced.map((entry) => entry.name),
    ['other', 'native'],
  )
  assert.deepEqual(replaced[1].files, ['qq'])

  const base = Array.from({ length: MAX_GROUPS }, (_, i) => ({
    name: `g${i}`,
    files: ['qq'],
  }))
  const next = upsertGroup(base, { name: 'new', files: ['qq'] })
  assert.equal(next.length, MAX_GROUPS)
  assert.equal(next[0].name, 'g1')
  assert.equal(next.at(-1).name, 'new')

  // An invalid group never corrupts the stored list.
  assert.deepEqual(upsertGroup([group], { name: '', files: ['qq'] }), [group])
  assert.deepEqual(upsertGroup(null, group), [group])
})

test('removeGroup removes by name and tolerates bad input', () => {
  assert.deepEqual(removeGroup([group, { name: 'other', files: ['qq'] }], 'native'), [
    { name: 'other', files: ['qq'] },
  ])
  assert.deepEqual(removeGroup([group], 'missing'), [group])
  assert.deepEqual(removeGroup(null, 'native'), [])
})

test('group paths follow the index path rules', () => {
  for (const path of [
    'qq',
    'resources/app/libbugly.so',
    'a b/c#d%e?f',
    'a'.repeat(255),
    'é'.repeat(127),
  ])
    assert.equal(validPath(path), true, path)
  for (const path of [
    '',
    null,
    42,
    '/abs',
    'a//b',
    'a/./b',
    'a/../b',
    'a\\b',
    'a\u0000b',
    'a\nb',
    'a/b/',
    'a'.repeat(256),
    'é'.repeat(128),
    'a'.repeat(4097),
  ])
    assert.equal(validPath(path), false, String(path))
})
