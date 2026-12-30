import { Zstd } from '@hpcc-js/wasm-zstd'
import * as xz from 'xz-decompress'

const ascii = new TextDecoder('ascii')

// Only the fixed-size ar headers and debian-binary are read into memory.
export async function members(file) {
  const text = async (start, size) =>
    ascii.decode(await file.slice(start, start + size).arrayBuffer())
  if ((await text(0, 8)) !== '!<arch>\n') throw new Error('不是有效的 DEB 安装包。')

  const result = {}
  let count = 0
  for (let pos = 8; pos < file.size; ) {
    if (++count > 128) throw new Error('DEB 成员过多。')
    const header = await text(pos, 60)
    const name = header.slice(0, 16).trimEnd().replace(/\/$/, '')
    const field = header.slice(48, 58).trim()
    if (header.slice(58) !== '`\n' || !/^\d+$/.test(field))
      throw new Error('DEB 成员头损坏。')
    const size = Number(field)
    const start = pos + 60
    pos = start + size + (size % 2)
    if (pos > file.size || (size % 2 && (await text(pos - 1, 1)) !== '\n'))
      throw new Error('DEB 成员长度或填充错误。')
    if (count === 1) {
      if (name !== 'debian-binary' || size !== 4 || (await text(start, 4)) !== '2.0\n')
        throw new Error('仅支持 Debian 2.0 格式的安装包。')
      continue
    }
    if (name === 'debian-binary') throw new Error('DEB 重复声明版本。')
    const match = /^(control|data)\.tar(.*)$/.exec(name)
    if (!match) continue
    const [, key, suffix] = match
    if (result[key]) throw new Error(`DEB 包含重复的 ${key}.tar。`)
    if (!['', '.gz', '.xz', '.zst'].includes(suffix))
      throw new Error('浏览器仅支持 XZ、gzip、Zstandard 和未压缩的 DEB。')
    result[key] = { blob: file.slice(start, start + size), suffix }
  }
  if (!result.control || !result.data) throw new Error('DEB 缺少 control.tar 或 data.tar。')
  return result
}

// Apply backpressure before decoding: even a short sequence of Zstd RLE
// blocks may expand to many MiB in one synchronous decompressChunk call.
export async function decode({ blob, suffix }, progress) {
  const reader = blob.stream().getReader()
  const step = suffix === '.zst' ? 512 : 16384
  let rest = new Uint8Array()
  let done = 0
  const input = new ReadableStream({
    async pull(controller) {
      if (!rest.length) {
        const next = await reader.read()
        if (next.done) return controller.close()
        rest = next.value
      }
      const chunk = rest.subarray(0, step)
      rest = rest.subarray(chunk.length)
      done += chunk.length
      progress?.(done)
      controller.enqueue(chunk)
    },
    cancel: () => reader.cancel(),
  })
  if (!suffix) return input
  if (suffix === '.gz') return input.pipeThrough(new DecompressionStream('gzip'))
  if (suffix === '.xz') {
    // The package exposes CommonJS in Node and named exports in Vite.
    const XzReadableStream = xz.XzReadableStream ?? xz.default.XzReadableStream
    return new XzReadableStream(input)
  }
  const zstd = await Zstd.load()
  zstd.resetDecompression()
  return input.pipeThrough(new TransformStream({
    transform(chunk, controller) {
      const bytes = zstd.decompressChunk(chunk)
      if (bytes.length) controller.enqueue(bytes)
    },
    flush() {
      zstd.decompressEnd()
    },
  }))
}
