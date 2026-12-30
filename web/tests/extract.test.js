import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import test from 'node:test'
import { gzipSync } from 'node:zlib'
import { Zstd } from '@hpcc-js/wasm-zstd'
import { unzipSync } from 'fflate'
import { unpack } from '../src/archive/index.js'
import { readTar } from '../src/archive/tar.js'
import { extractDeb } from '../src/extract.js'

const sha = (bytes) => createHash('sha256').update(bytes).digest('hex')
const content = Buffer.from('LQPM fixture\n')
const qq = { path: 'qq', size: content.length, executable: true, sha256: sha(content) }
const notes = { ...qq, path: 'resources/app/data/notes.txt', executable: false }
const build = (bytes, files = [qq, notes]) => ({
  version: '3.2.35-54395', arch: 'amd64', size: bytes.length, sha256: sha(bytes), files,
})
const run = (bytes, paths = ['qq'], files) =>
  unpack(new Blob([bytes]), build(bytes, files), paths)

// Reuse the same offline, synthetic XZ package as the CLI. Never depend on
// generated public assets or the availability of an upstream download.
function fixture(options = {}) {
  return execFileSync('python3', ['-B', '-c', `
import json, sys
from make_deb import build_deb
sys.stdout.buffer.write(build_deb(**json.loads(sys.argv[1])))
`, JSON.stringify(options)], { cwd: new URL('../../fixtures/', import.meta.url) })
}

const demo = fixture()

test('XZ fixture: single original file, ignoring unrelated symlinks', async () => {
  const { name, blob } = await run(fixture({ evil_symlink: true }), [notes.path])
  assert.equal(name, 'notes.txt')
  assert.equal(await blob.text(), content.toString())
})

test('XZ fixture: ZIP hierarchy, Unix modes and byte progress', async () => {
  const events = []
  const { name, blob } = await unpack(
    new Blob([demo]), build(demo), [notes.path, 'qq'], (value) => events.push(value),
  )
  assert.equal(name, 'linuxqq-3.2.35-54395.zip')
  assert.equal(blob.type, 'application/zip')
  const bytes = Buffer.from(await blob.arrayBuffer())
  const files = unzipSync(bytes)
  assert.deepEqual(Object.keys(files).sort(), ['qq', notes.path])
  for (const file of Object.values(files)) assert.deepEqual(Buffer.from(file), content)

  let offset = bytes.readUInt32LE(bytes.length - 6)
  for (const item of [qq, notes]) {
    assert.equal(bytes.readUInt32LE(offset), 0x02014b50)
    assert.equal(bytes[offset + 5], 3)
    assert.equal(bytes.readUInt16LE(offset + 40), item.executable ? 0o100755 : 0o100644)
    offset += 46 + bytes.readUInt16LE(offset + 28) + bytes.readUInt16LE(offset + 30)
  }
  assert.deepEqual([...new Set(events.map((e) => e.phase))], ['verify', 'extract', 'zip'])
  for (const phase of ['verify', 'extract', 'zip']) {
    const stage = events.filter((e) => e.phase === phase)
    assert.equal(stage[0].done, 0)
    assert.ok(stage[0].total > 0)
    assert.equal(stage.at(-1).done, stage[0].total)
  }
})

test('selection, size, package SHA-256 and per-file SHA-256 fail closed', async () => {
  const file = new Blob([demo])
  const index = build(demo)
  await assert.rejects(unpack(file, { ...index, size: 1 }, ['qq']), /DEB 大小/)
  await assert.rejects(unpack(file, { ...index, sha256: sha('') }, ['qq']), /DEB 的 SHA/)
  await assert.rejects(run(demo, ['qq'], [{ ...qq, sha256: sha('') }]), /文件 SHA/)
  await assert.rejects(run(demo, ['qq'], [{ ...qq, size: 1 }]), /文件大小/)
  await assert.rejects(run(demo, ['qq'], [{ ...qq, size: 2 ** 30 + 1 }]), /1 GiB/)
  await assert.rejects(run(demo, ['qq'], [{ ...qq, executable: false }]), /权限/)
  await assert.rejects(run(demo, []), /请先选择/)
  await assert.rejects(run(demo, ['missing']), /不在索引/)
  await assert.rejects(run(demo, ['missing'], [{ ...qq, path: 'missing' }]), /缺少所选/)
  await assert.rejects(run(demo, ['qq', 'qq']), /重复选择/)
  await assert.rejects(run(demo, ['qq'], [qq, qq]), /重复路径/)
  for (const path of ['/abs', '../bad', 'a/..', '.\\b', 'a//b', 'C:/b', 'a\0b', 'NUL.txt', 'a\u202eb']) {
    await assert.rejects(run(demo, [path], [{ ...qq, path }]), /路径/)
  }
  for (const path of ['QQ', 'qq/child']) {
    await assert.rejects(run(demo, ['qq', path], [qq, { ...qq, path }]), /路径冲突/)
  }
})

test('scan the whole tar even if the selected file appeared first', async () => {
  await assert.rejects(run(fixture({ escape_entry: true })), /路径/)
  await assert.rejects(run(fixture({ duplicate_entry: true })), /重复路径/)
  const link = 'resources/app/sharp-lib/libvips-cpp.so'
  await assert.rejects(run(demo, [link], [{ ...qq, path: link }]), /链接/)
  const corrupt = Buffer.from(demo)
  corrupt[corrupt.length - 10] ^= 1
  await assert.rejects(run(corrupt))
})

function member(name, bytes) {
  const header = name.padEnd(16) + ' '.repeat(32) + String(bytes.length).padEnd(10) + '`\n'
  return Buffer.concat([Buffer.from(header), bytes, Buffer.alloc(bytes.length % 2, 10)])
}

function tar(path, body, type = '0', size = body.length) {
  const header = Buffer.alloc(512)
  header.write(path)
  header.write('0000755', 100)
  header.write(size.toString(8).padStart(11, '0'), 124)
  header.fill(32, 148, 156)
  header.write(type, 156)
  header.write('ustar', 257)
  const checksum = header.reduce((sum, n) => sum + n, 0)
  header.write(checksum.toString(8).padStart(6, '0') + '\0 ', 148)
  return Buffer.concat([header, body, Buffer.alloc((512 - body.length % 512) % 512 + 1024)])
}

const plain = tar('./opt/QQ/qq', content)
function deb(bytes, suffix = '', arch = 'amd64') {
  return Buffer.concat([
    Buffer.from('!<arch>\n'),
    member('debian-binary/', Buffer.from('2.0\n')),
    member('control.tar', tar('./control', Buffer.from(`Architecture: ${arch}\n`))),
    member(`data.tar${suffix}`, bytes),
  ])
}

test('uncompressed, gzip and streaming Zstandard members', async () => {
  const zstd = await Zstd.load()
  const compressed = zstd.compress(plain)
  for (const bytes of [deb(plain), deb(gzipSync(plain), '.gz'), deb(compressed, '.zst')]) {
    assert.equal(await (await run(bytes)).blob.text(), content.toString())
  }
  await assert.rejects(run(deb(compressed.slice(0, -1), '.zst')))
  await assert.rejects(run(deb(gzipSync(plain).slice(0, -1), '.gz')))
})

test('reject bad ar members, non-amd64 control and invalid tar headers', async () => {
  const valid = deb(plain)
  await assert.rejects(run(valid.slice(1)), /DEB/)
  await assert.rejects(run(valid.slice(0, -1)), /长度/)
  await assert.rejects(run(Buffer.concat([valid, member('data.tar', plain)])), /重复/)
  await assert.rejects(run(deb(plain, '.other')), /仅支持/)
  await assert.rejects(run(deb(plain, '', 'arm64')), /amd64/)
  await assert.rejects(run(deb(plain, '', 'amd64\n continued')), /amd64/)
  const corrupt = Buffer.from(plain)
  corrupt[0] ^= 1
  await assert.rejects(run(deb(corrupt)), /文件头校验/)
  await assert.rejects(run(deb(plain.slice(0, -512))), /不完整/)
  await assert.rejects(run(deb(tar('opt/QQ/qq', content, '0', 2 ** 30 + 1))), /过大/)
  await assert.rejects(run(deb(tar('opt/QQ/qq', Buffer.alloc(0), '1'))), /链接/)
  for (const path of ['opt/QQ/qq/', '/opt/QQ/qq', 'opt/QQ/qq\0other', 'opt/QQ/../qq']) {
    await assert.rejects(run(deb(tar(path, content))), /路径/)
  }
  await assert.rejects(readTar(new Blob([plain]).stream(), 1024, () => {}), /上限/)
})

test('pre-abort and in-flight abort reject with AbortError and release the worker', async () => {
  const cancelled = { name: 'AbortError' }
  await assert.rejects(extractDeb(null, null, [], { signal: AbortSignal.abort() }), cancelled)
  const previous = globalThis.Worker
  let stopped = false
  globalThis.Worker = class {
    postMessage() {}
    terminate() { stopped = true }
  }
  try {
    const controller = new AbortController()
    const result = extractDeb(null, null, [], { signal: controller.signal })
    controller.abort()
    await assert.rejects(result, cancelled)
    assert.equal(stopped, true)
  } finally {
    if (previous) globalThis.Worker = previous
    else delete globalThis.Worker
  }
})
