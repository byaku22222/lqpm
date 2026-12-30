const utf8 = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true })
const encoder = new TextEncoder()
const BLOCK = 512
export const GiB = 1024 ** 3

export function checkPath(path) {
  if (
    typeof path !== 'string' ||
    /[\\:\p{Cc}\p{Bidi_Control}]/u.test(path) ||
    encoder.encode(path).length > 4096 ||
    path.split('/').some((part) =>
      !part || /[. ]$/.test(part) || encoder.encode(part).length > 255 ||
      /^(con|prn|aux|nul|com[1-9]|lpt[1-9])(\.|$)/i.test(part),
    )
  ) throw new Error('文件路径不安全或过长。')
}

function string(bytes) {
  const end = bytes.indexOf(0)
  if (end >= 0 && bytes.subarray(end).some(Boolean))
    throw new Error('tar 路径包含无效的空字符。')
  try {
    return utf8.decode(end < 0 ? bytes : bytes.subarray(0, end))
  } catch {
    throw new Error('tar 包含非 UTF-8 路径。')
  }
}

function octal(bytes) {
  const text = utf8.decode(bytes).replace(/[\0 ]+$/, '').trimStart()
  if (!/^[0-7]+$/.test(text)) throw new Error('tar 数字字段无效。')
  return parseInt(text, 8)
}

function header(bytes) {
  let sum = 0
  for (let i = 0; i < BLOCK; i++)
    sum += i >= 148 && i < 156 ? 32 : bytes[i]
  if (sum !== octal(bytes.subarray(148, 156)))
    throw new Error('tar 文件头校验失败。')
  let name = string(bytes.subarray(0, 100))
  if (string(bytes.subarray(257, 263)) === 'ustar') {
    const prefix = string(bytes.subarray(345, 500))
    if (prefix) name = `${prefix}/${name}`
  }
  return {
    name,
    type: String.fromCharCode(bytes[156] || 48),
    size: octal(bytes.subarray(124, 136)),
    executable: Boolean(octal(bytes.subarray(100, 108)) & 0o111),
  }
}

// Keep one decompressed chunk. A visitor can consume the current file only;
// ignored entries, links and padding never become filesystem objects.
export async function readTar(stream, limit, visit) {
  const reader = stream.getReader()
  let rest = new Uint8Array()
  let received = 0
  async function more() {
    while (!rest.length) {
      const { value, done } = await reader.read()
      if (done) return false
      received += value.length
      if (received > limit) throw new Error('tar 解压后超过安全上限。')
      rest = value
    }
    return true
  }
  async function take(size, consume) {
    for (let offset = 0; offset < size;) {
      if (!rest.length && !(await more())) throw new Error('tar 文件不完整。')
      const chunk = rest.subarray(0, size - offset)
      consume?.(chunk, offset)
      offset += chunk.length
      rest = rest.subarray(chunk.length)
    }
  }
  async function read(size) {
    const bytes = new Uint8Array(size)
    await take(size, (chunk, offset) => bytes.set(chunk, offset))
    return bytes
  }

  const seen = new Set()
  let longName
  let longLink = false
  let nameBudget = 16 * 1024 ** 2
  try {
    for (let count = 0; ; count++) {
      const block = await read(BLOCK)
      if (!block.some(Boolean)) {
        if (longName !== undefined || longLink || (await read(BLOCK)).some(Boolean))
          throw new Error('tar 结束标记无效。')
        // Finish the compression stream, including its integrity checks.
        while (await more()) {
          if (rest.some(Boolean)) throw new Error('tar 尾部包含额外数据。')
          rest = rest.subarray(rest.length)
        }
        if (received % BLOCK) throw new Error('tar 长度无效。')
        return
      }
      if (count >= 100000) throw new Error('tar 文件数量超过安全上限。')
      const entry = header(block)
      const { type, size } = entry
      if (size > GiB || size > limit) throw new Error('tar 成员过大。')
      if (type === 'L' || type === 'K') {
        if (!size || size > 4097 || (type === 'L' ? longName !== undefined : longLink))
          throw new Error('GNU tar 长路径声明无效。')
        if (type === 'L') longName = string(await read(size))
        else {
          longLink = true
          await take(size)
        }
      } else {
        if (!'0123456'.includes(type) || (type !== '0' && size) ||
            (longLink && type !== '1' && type !== '2'))
          throw new Error('tar 成员类型或长度不受支持。')
        const raw = longName ?? entry.name
        longName = undefined
        longLink = false
        if (type === '5' && (raw === './' || raw === '.')) continue
        let path = raw.replace(/^(\.\/)+/, '')
        if (type === '5') path = path.replace(/\/$/, '')
        checkPath(path)
        nameBudget -= path.length
        if (nameBudget < 0) throw new Error('tar 路径总长度过大。')
        if (seen.has(path)) throw new Error(`tar 包含重复路径：${path}`)
        seen.add(path)
        const sink = visit({ ...entry, path })
        await take(size, sink?.write)
        sink?.end()
      }
      await take((BLOCK - size % BLOCK) % BLOCK)
    }
  } finally {
    await reader.cancel().catch(() => {})
  }
}
