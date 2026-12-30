import { createSHA256 } from 'hash-wasm'
import { Zip, ZipPassThrough } from 'fflate'
import { decode, members } from './deb.js'
import { checkPath, GiB, readTar } from './tar.js'

const MiB = 1024 ** 2
const digest = (value) => typeof value === 'string' && /^[a-f0-9]{64}$/i.test(value)

function selection(file, build, paths) {
  if (
    build?.arch !== 'amd64' || !/^\d+\.\d+\.\d+-\d+$/.test(build.version) ||
    !digest(build.sha256) || !Array.isArray(build.files) || build.files.length > 100000
  ) throw new Error('构建索引无效，请刷新页面。')
  if (!(file instanceof Blob) || !file.size || file.size !== build.size)
    throw new Error('DEB 大小与索引不符，请确认版本并重新下载。')
  if (file.size > GiB) throw new Error('DEB 超过 1 GiB，请改用 CLI。')
  if (!Array.isArray(paths) || !paths.length) throw new Error('请先选择要提取的文件。')
  if (paths.length > 65535) throw new Error('选择文件过多，请分批提取。')
  const files = new Map()
  for (const item of build.files) {
    checkPath(item?.path)
    if (files.has(item.path)) throw new Error(`索引包含重复路径：${item.path}`)
    files.set(item.path, item)
  }
  const selected = new Map()
  const portable = new Set()
  let total = 0
  for (const path of paths) {
    checkPath(path)
    const item = files.get(path)
    if (!item) throw new Error(`所选文件不在索引中：${path}`)
    if (selected.has(path)) throw new Error(`重复选择文件：${path}`)
    const key = path.normalize('NFC').toLowerCase()
    if (portable.has(key)) throw new Error(`ZIP 路径冲突：${path}`)
    portable.add(key)
    if (
      !digest(item.sha256) || typeof item.executable !== 'boolean' ||
      !Number.isSafeInteger(item.size) || item.size < 0
    ) throw new Error(`文件索引无效：${path}`)
    total += item.size
    if (total > GiB) throw new Error('所选文件超过 1 GiB，请分批提取或改用 CLI。')
    selected.set(path, item)
  }
  // Do not emit a regular file as another file's parent directory.
  for (const path of portable) {
    for (let i = path.indexOf('/'); i !== -1; i = path.indexOf('/', i + 1)) {
      if (portable.has(path.slice(0, i))) throw new Error(`ZIP 路径冲突：${path}`)
    }
  }
  return selected
}

async function checkControl(control) {
  let found = false
  await readTar(await decode(control), 64 * MiB, ({ path, type, size }) => {
    if (path !== 'control') return
    if (type !== '0' || size > MiB) throw new Error('DEB 控制文件无效。')
    const bytes = new Uint8Array(size)
    return {
      write: (chunk, offset) => bytes.set(chunk, offset),
      end() {
        const text = new TextDecoder().decode(bytes)
        const arch = text.match(/^Architecture:.*(?:\r?\n[ \t].*)*/gim)
        if (arch?.length !== 1 || !/^Architecture:[ \t]*amd64[ \t]*$/i.test(arch[0]))
          throw new Error('请选择 amd64 架构的 DEB 安装包。')
        found = true
      },
    }
  })
  if (!found) throw new Error('DEB 缺少控制文件。')
}

// Store (rather than recompress) selected bytes as they pass through.
// Periodically hand them off to Blob storage instead of retaining a second
// archive-sized JS buffer. Nothing is published until every check succeeds.
function output(multiple) {
  const parts = []
  let pending = []
  let size = 0
  function flush() {
    if (size) parts.push(new Blob(pending))
    pending = []
    size = 0
  }
  function append(bytes) {
    if (!bytes.length) return
    // A tiny selected slice must not keep a large decoder buffer alive.
    pending.push(bytes.buffer.byteLength > 4 * bytes.length ? bytes.slice() : bytes)
    size += bytes.length
    if (size >= 2 * MiB || pending.length >= 1024) flush()
  }
  const zip = multiple && new Zip((error, bytes) => {
    if (error) throw new Error('生成 ZIP 失败，请减少所选文件数量。')
    append(bytes)
  })
  return {
    open(item) {
      if (!zip) return append
      const entry = new ZipPassThrough(item.path)
      entry.os = 3 // Unix, regular files only; never preserve setuid/setgid.
      entry.attrs = (item.executable ? 0o100755 : 0o100644) << 16
      zip.add(entry)
      return (chunk, final) => entry.push(chunk, final)
    },
    finish(progress) {
      if (zip) {
        zip.end()
        flush()
        const length = parts.reduce((n, part) => n + part.size, 0)
        progress({ phase: 'zip', done: 0, total: length })
        const blob = new Blob(parts, { type: 'application/zip' })
        progress({ phase: 'zip', done: blob.size, total: length })
        return blob
      }
      flush()
      return new Blob(parts, { type: 'application/octet-stream' })
    },
  }
}

function measure(progress, phase, total) {
  let last = -MiB
  return (done) => {
    if (done - last >= MiB || done === total) {
      progress({ phase, done, total })
      last = done
    }
  }
}

export async function unpack(file, build, paths, progress = () => {}) {
  const selected = selection(file, build, paths)
  const verify = measure(progress, 'verify', file.size)
  verify(0)
  const hash = await createSHA256()
  let read = 0
  const reader = file.stream().getReader()
  while (true) {
    const { value, done } = await reader.read()
    if (done) break
    hash.update(value)
    read += value.length
    verify(read)
  }
  if (read !== file.size || hash.digest() !== build.sha256.toLowerCase())
    throw new Error('DEB 的 SHA-256 与索引不符，请确认版本并重新下载。')

  const { control, data } = await members(file)
  const extract = measure(progress, 'extract', data.blob.size)
  extract(0)
  await checkControl(control)
  const multiple = paths.length > 1
  const result = output(multiple)
  await readTar(await decode(data, extract), 4 * GiB, (entry) => {
    if (!entry.path.startsWith('opt/QQ/')) return
    const path = entry.path.slice(7)
    const item = selected.get(path)
    if (!item) return
    if (entry.type !== '0') throw new Error(`不能提取链接或特殊文件：${path}`)
    if (entry.size !== item.size || entry.executable !== item.executable)
      throw new Error(`文件大小或权限与索引不符：${path}`)
    const push = result.open(item)
    hash.init()
    return {
      write(chunk) {
        hash.update(chunk)
        push(chunk, false)
      },
      end() {
        if (hash.digest() !== item.sha256.toLowerCase())
          throw new Error(`文件 SHA-256 与索引不符：${path}`)
        push(new Uint8Array(), true)
        selected.delete(path)
      },
    }
  })
  if (selected.size) throw new Error(`DEB 缺少所选文件：${selected.keys().next().value}`)
  return {
    blob: result.finish(progress),
    name: multiple ? `linuxqq-${build.version}.zip` : paths[0].split('/').pop(),
  }
}
