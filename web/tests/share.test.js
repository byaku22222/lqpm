import assert from 'node:assert/strict'
import test from 'node:test'
import {
  MAX_SHARE_FILES,
  MAX_SHARE_QUERY,
  exportManifest,
  manifestName,
  nativeLinks,
  parseShare,
  shareLink,
  shareQuery,
  shareSelector,
} from '../src/share.js'

const digest = (char) => char.repeat(64)
const files = [
  { path: 'qq', size: 10, sha256: digest('a'), executable: true },
  {
    path: 'resources/app/libbugly.so',
    size: 20,
    sha256: digest('b'),
    executable: false,
  },
  {
    path: 'resources/app/data/notes.txt',
    size: 30,
    sha256: digest('c'),
    executable: false,
  },
]
const build = {
  version: '3.2.35-54395',
  arch: 'amd64',
  sha256: `c044e936fa60${'0'.repeat(52)}`,
  size: 100,
  demo: false,
  source_url: 'https://qqdl.gtimg.cn/qqfile/linuxqq.deb',
  files,
  profiles: { full: files.map((file) => file.path), native: ['resources/app/libbugly.so'] },
}

test('native links use the fixed Release layout only with a native profile', () => {
  const base = 'https://github.com/byaku22222/lqpm/releases/download'
  const tag = 'linuxqq-3.2.35-54395-amd64-c044e936fa60'
  assert.deepEqual(nativeLinks(build), {
    tag,
    bundle: {
      name: 'linuxqq_3.2.35-54395_amd64_native.tar.xz',
      url: `${base}/${tag}/linuxqq_3.2.35-54395_amd64_native.tar.xz`,
    },
    manifest: {
      name: 'linuxqq_3.2.35-54395_amd64_native.json',
      url: `${base}/${tag}/linuxqq_3.2.35-54395_amd64_native.json`,
    },
  })
  // Uppercase digests still produce the lowercase Release tag.
  assert.match(
    nativeLinks({ ...build, sha256: build.sha256.toUpperCase() }).bundle.url,
    /-c044e936fa60\/linuxqq_/,
  )
  assert.equal(nativeLinks({ ...build, profiles: { full: ['qq'] } }), null)
  assert.equal(nativeLinks({ ...build, profiles: { native: [] } }), null)
  assert.equal(nativeLinks({ ...build, profiles: undefined }), null)
  assert.equal(nativeLinks({ ...build, profiles: null }), null)
  assert.equal(nativeLinks({ ...build, demo: true }), null)
  assert.equal(nativeLinks({ ...build, arch: 'arm64' }), null)
  assert.equal(nativeLinks(null), null)
})

test('share query round-trips the version and selected paths', () => {
  const paths = files.map((file) => file.path)
  const { query, included, omitted } = shareQuery(build, paths)
  assert.deepEqual(included, paths)
  assert.equal(omitted, 0)
  assert.equal(
    query,
    'v=3.2.35-54395@c044e936fa60&f=qq&f=resources/app/libbugly.so&f=resources/app/data/notes.txt',
  )
  const parsed = parseShare(`?${query}`, [build])
  assert.equal(parsed.build, build)
  assert.deepEqual(parsed.files, paths)
  assert.equal(shareSelector(build), '3.2.35-54395@c044e936fa60')
})

test('share query encodes reserved characters and ignores unknown paths', () => {
  const odd = { ...build, files: [{ path: 'a b&c#d%e?f/g', size: 1, sha256: digest('a'), executable: false }] }
  const { query, included, omitted } = shareQuery(odd, [
    odd.files[0].path,
    odd.files[0].path,
    'missing',
    42,
    null,
  ])
  assert.deepEqual(included, [odd.files[0].path])
  assert.equal(omitted, 0)
  assert.equal(query.includes('%2F'), false)
  assert.deepEqual(parseShare(`?${query}`, [odd]).files, [odd.files[0].path])
})

test('share parsing ignores invalid versions, paths and duplicates', () => {
  const search = `?v=${shareSelector(build)}&f=qq&f=missing&f=qq&f=resources%2Fapp%2Flibbugly.so&f=../escape`
  assert.deepEqual(parseShare(search, [build]).files, [
    'qq',
    'resources/app/libbugly.so',
  ])
  assert.deepEqual(parseShare('?v=9.9.9-1@aaaaaaaaaaaa&f=qq', [build]), {
    build: null,
    files: [],
  })
  assert.deepEqual(parseShare('?f=qq', [build]), { build: null, files: [] })
  assert.deepEqual(parseShare('?v=bad&f=qq', [build]), { build: null, files: [] })
  assert.deepEqual(parseShare('?v=3.2.35-54395@c044e936fa6&f=qq', [build]), {
    build: null,
    files: [],
  })
  assert.deepEqual(parseShare('', [build]), { build: null, files: [] })
  assert.deepEqual(parseShare(undefined, [build]), { build: null, files: [] })
  // A selector is matched by version and digest prefix, not by a raw string.
  assert.equal(
    parseShare(`?v=3.2.35-54395@${build.sha256.slice(0, 12).toUpperCase()}&f=qq`, [build]).build,
    build,
  )
  // Paths that only exist in another build are ignored.
  const other = { ...build, sha256: digest('f'), files: [{ path: 'other', size: 1, sha256: digest('d'), executable: false }] }
  assert.deepEqual(parseShare(`?v=${shareSelector(build)}&f=other`, [build, other]).files, [])
  // A URLSearchParams instance is accepted as well.
  assert.deepEqual(parseShare(new URLSearchParams({ v: shareSelector(build), f: 'qq' }), [build]).files, ['qq'])
})

test('share links stay within the item and query length limits', () => {
  const many = Array.from({ length: MAX_SHARE_FILES + 3 }, (_, i) => ({
    path: `f/${i}`,
    size: 1,
    sha256: digest('a'),
    executable: false,
  }))
  const big = { ...build, files: many }
  const { included, omitted, query } = shareQuery(big, many.map((file) => file.path))
  assert.equal(included.length, MAX_SHARE_FILES)
  assert.equal(omitted, 3)
  assert.ok(query.length <= MAX_SHARE_QUERY)
  assert.deepEqual(parseShare(`?${query}`, [big]).files, included)

  const long = {
    ...build,
    files: [
      { path: 'a'.repeat(500), size: 1, sha256: digest('a'), executable: false },
      files[0],
    ],
  }
  const limited = shareQuery(long, [long.files[0].path, 'qq'], { maxLength: 120 })
  assert.deepEqual(limited.included, ['qq'])
  assert.equal(limited.omitted, 1)
  assert.ok(limited.query.length <= 120)

  const tiny = shareQuery(build, ['qq'], { maxLength: 4 })
  assert.equal(tiny.query, '')
  assert.deepEqual(tiny.included, [])
  assert.equal(tiny.omitted, 1)
})

test('share links replace the query, drop the hash and reject bad bases', () => {
  const { href, query } = shareLink(
    build,
    ['qq'],
    'https://example.test/registry/?v=old&x=1#export',
  )
  assert.equal(href, `https://example.test/registry/?${query}`)
  assert.equal(href.includes('#'), false)
  assert.deepEqual(parseShare(new URL(href).search, [build]).files, ['qq'])
  assert.equal(shareLink(build, ['qq'], 'not a url').href, '')
  assert.equal(shareLink(null, ['qq'], 'https://example.test/').href, 'https://example.test/')
})

test('manifest carries version, digest and the selected file records', () => {
  const manifest = exportManifest(build, [
    'resources/app/data/notes.txt',
    'missing',
    'qq',
  ])
  assert.equal(manifest.version, '3.2.35-54395')
  assert.equal(manifest.arch, 'amd64')
  assert.equal(manifest.sha256, build.sha256)
  assert.deepEqual(manifest.files, [
    { path: 'qq', sha256: digest('a'), size: 10, executable: true },
    {
      path: 'resources/app/data/notes.txt',
      sha256: digest('c'),
      size: 30,
      executable: false,
    },
  ])
  assert.deepEqual(JSON.parse(JSON.stringify(manifest)), manifest)
  assert.deepEqual(exportManifest(build, []).files, [])
  assert.equal(manifestName(build), 'linuxqq-3.2.35-54395-c044e936fa60-files.json')
})
