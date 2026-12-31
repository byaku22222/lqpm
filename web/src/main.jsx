import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { createRoot } from 'react-dom/client'
import { Masthead, useTerminal } from './terminal'
import { bytes, count, ExportFiles } from './selection'
import {
  MAX_SHARE_FILES,
  MAX_SHARE_QUERY,
  exportManifest,
  manifestName,
  nativeLinks,
  parseShare,
  shareLink,
} from './share'
import { defaultComparison, diffBuilds } from './diff'
import {
  MAX_GROUP_NAME,
  getStorage,
  readGroups,
  removeGroup,
  upsertGroup,
  writeGroups,
} from './groups'
import './style.css'

const indexUrl = './api/v1/index.json'
const projectUrl = 'https://github.com/byaku22222/lqpm'
const quote = (s) => `'${String(s).replaceAll("'", "'\\''")}'`
const selector = (b) =>
  b.demo ? b.version : `${b.version}@${b.sha256.slice(0, 12).toLowerCase()}`
const isHash = (s) => typeof s === 'string' && /^[a-f\d]{64}$/i.test(s)
const validBuild = (b) =>
  b &&
  typeof b.version === 'string' &&
  /^\d+\.\d+\.\d+-\d+$/.test(b.version) &&
  b.version
    .split(/[.-]/)
    .every((n) => String(Number(n)) === n && Number(n) <= 0xffffffff) &&
  b.arch === 'amd64' &&
  isHash(b.sha256) &&
  Number.isSafeInteger(b.size) &&
  b.size > 0 &&
  typeof b.demo === 'boolean' &&
  Array.isArray(b.files) &&
  b.files.every(
    (f) =>
      f &&
      typeof f.path === 'string' &&
      !/[\\\p{Cc}\p{Cs}]/u.test(f.path) &&
      f.path.split('/').every((s) => s && s !== '.' && s !== '..') &&
      Number.isSafeInteger(f.size) &&
      f.size >= 0 &&
      isHash(f.sha256) &&
      typeof f.executable === 'boolean',
  ) &&
  new Set(b.files.map((f) => f.path)).size === b.files.length &&
  Array.isArray(b.profiles?.full) &&
  (b.profiles.native === undefined || Array.isArray(b.profiles.native))

function safeSource(value) {
  try {
    const url = new URL(value)
    if (url.protocol === 'https:' && !url.username && !url.password) return url
  } catch {
    return null
  }
}

function official(build) {
  const url = safeSource(build.source_url)
  return (
    !build.demo &&
    url?.origin === 'https://qqdl.gtimg.cn' &&
    url.pathname.startsWith('/qqfile/') &&
    url.pathname.endsWith('.deb') &&
    !/[?#]/.test(url.href)
  )
}

function backupUrl({ version, arch, sha256 }) {
  const tag = `linuxqq-${version}-${arch}-${sha256.slice(0, 12)}`
  return `${projectUrl}/releases/download/${tag}/linuxqq_${version}_${arch}.deb`
}

function useRegistry() {
  const [builds, setBuilds] = useState(null)
  const [error, setError] = useState('')
  const [attempt, setAttempt] = useState(0)
  useEffect(() => {
    const controller = new AbortController()
    setError('')
    fetch(indexUrl, { signal: controller.signal })
      .then((r) => {
        if (!r.ok) throw new Error(`HTTP ${r.status}`)
        return r.json()
      })
      .then((json) => {
        if (
          json?.schema !== 1 ||
          !Array.isArray(json.builds) ||
          !json.builds.every(validBuild)
        ) {
          throw new Error('索引格式不符合 schema 1')
        }
        setBuilds(
          json.builds.sort(
            (a, b) =>
              Number(a.demo) - Number(b.demo) ||
              b.version.localeCompare(a.version, 'en', { numeric: true }),
          ),
        )
      })
      .catch((e) => {
        if (e.name !== 'AbortError') setError(e.message)
      })
    return () => controller.abort()
  }, [attempt])
  return { builds, error, retry: () => setAttempt((n) => n + 1) }
}

// A probe is supplementary. Never wait for it to render a usable registry.
function useProbe(enabled) {
  const [probe, setProbe] = useState(null)
  useEffect(() => {
    if (!enabled) return
    const controller = new AbortController()
    let expiry
    fetch('./api/v1/status.json', { signal: controller.signal })
      .then((r) => (r.ok ? r.json() : null))
      .then((data) => {
        if (
          controller.signal.aborted ||
          data?.schema !== 1 ||
          !/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z$/.test(data.checked_at)
        )
          return
        const time = Date.parse(data.checked_at)
        const age = Date.now() - time
        if (!Number.isFinite(time) || age < 0) return
        const remaining = 86400000 - age
        setProbe({ ...data, stale: remaining <= 0 })
        if (remaining > 0) {
          expiry = setTimeout(
            () => setProbe({ ...data, stale: true }),
            remaining,
          )
        }
      })
      .catch(() => {}) // Missing or malformed status is simply unknown.
    return () => {
      controller.abort()
      clearTimeout(expiry)
    }
  }, [enabled])
  return probe
}

function SourceStatus({ build, probe, detail = false }) {
  if (!official(build)) return null
  const record = probe?.builds?.[build.sha256.toLowerCase()]
  const matches = record?.source_url === build.source_url
  const status = matches && !probe.stale ? record.status : 'unknown'
  const label =
    status === 'available'
      ? '可用'
      : status === 'unavailable'
        ? '不可用'
        : '未知'
  const checked = matches
    ? new Date(probe.checked_at).toLocaleString('zh-CN', { hour12: false })
    : ''
  const title = matches
    ? `检查于 ${checked}${Number.isInteger(record.http_status) ? ` · HTTP ${record.http_status}` : ''}${probe.stale ? ' · 已超过 24 小时' : ''}`
    : '暂无该构建的官方源检查记录'
  return (
    <span className="source-status" title={title}>
      <span
        className={
          status === 'available'
            ? 'available'
            : status === 'unavailable'
              ? 'unavailable'
              : ''
        }
      >
        官方源{label}
      </span>
      {detail && checked && (
        <time dateTime={probe.checked_at}>
          {probe.stale ? '已过期' : '检查于'} {checked}
        </time>
      )}
    </span>
  )
}

function Copy({ value, label }) {
  const [status, setStatus] = useState('')
  const timeout = useRef()
  useEffect(() => {
    setStatus('')
    return () => clearTimeout(timeout.current)
  }, [value])
  async function copy() {
    try {
      await navigator.clipboard.writeText(value)
      setStatus('已复制')
    } catch {
      setStatus('请手动复制')
    }
    clearTimeout(timeout.current)
    timeout.current = setTimeout(() => setStatus(''), 1800)
  }
  return (
    <button className="copy" onClick={copy} aria-label={`复制${label}`}>
      [<span aria-live="polite">{status || '复制'}</span>]
    </button>
  )
}

function Panel({ title, extra, children, className, id }) {
  return (
    <section id={id} className={`panel ${className}`} aria-label={title}>
      <div className="legend">
        <h2>{title}</h2>
        {extra}
      </div>
      {children}
    </section>
  )
}

function Search({ name, hint, shortcut, value, onChange }) {
  return (
    <label className="search">
      <span aria-hidden="true">&gt;</span>
      <input
        type="text"
        spellCheck="false"
        autoComplete="off"
        value={value}
        aria-label={name}
        placeholder={hint}
        onChange={(e) => onChange(e.target.value)}
        data-shortcut={shortcut}
        aria-keyshortcuts={shortcut}
        onKeyDown={(e) => {
          if (e.key === 'Escape' && !e.nativeEvent.isComposing) {
            if (value) onChange('')
            else e.target.blur()
          }
        }}
      />
      {value ? (
        <button
          type="button"
          onClick={() => onChange('')}
          aria-label={`清空${name}`}
        >
          [x]
        </button>
      ) : (
        <kbd>{shortcut}</kbd>
      )}
    </label>
  )
}

function Digest({ value, label }) {
  return (
    <div className="digest">
      <span className="dim">SHA-256</span>
      <code>{value}</code>
      <Copy value={value} label={`${label} SHA-256`} />
    </div>
  )
}

function NativeLinks({ build }) {
  const native = nativeLinks(build)
  if (!native) return null
  return (
    <div className="native">
      <div className="native-links">
        <span>native 运行集</span>
        <a
          className="backup"
          href={native.bundle.url}
          target="_blank"
          rel="noreferrer"
          title={native.bundle.url}
        >
          <span aria-hidden="true">↓</span> 下载 tar.xz
        </a>
        <a
          className="backup"
          href={native.manifest.url}
          target="_blank"
          rel="noreferrer"
          title={native.manifest.url}
        >
          清单 JSON
        </a>
      </div>
      <p className="dim">
        <code>{native.bundle.name}</code> 是已安装 native 文件集合的确定性
        tar.xz（不是完整 DEB），用于离线或直接下载 native 组件；压缩包根目录对应{' '}
        <code>resources/app/</code>。大小不在索引中，此处不显示。
      </p>
    </div>
  )
}

function Package({ build, probe }) {
  const source = safeSource(build.source_url)
  return (
    <section className="package" aria-label="构建详情">
      <div className="package-top">
        <div className="version-title">
          <h2>{build.version}</h2>
          <span>{build.arch}</span>
        </div>
        {source ? (
          <div className="downloads">
            <a
              className="download"
              href={source.href}
              target="_blank"
              rel="noreferrer"
              title={source.href}
            >
              <span aria-hidden="true">↓</span> 下载 DEB
            </a>
            {official(build) && (
              <a
                className="backup"
                href={backupUrl(build)}
                target="_blank"
                rel="noreferrer"
              >
                GitHub 备份
              </a>
            )}
          </div>
        ) : (
          <span className="dim">本地导入</span>
        )}
      </div>
      {build.demo && (
        <p className="demo-notice">[DEMO] 合成测试包，不含 QQ 二进制。</p>
      )}
      <div className="metrics">
        <span>
          包大小 <b>{bytes(build.size)}</b>
        </span>
        <span>
          文件 <b>{count(build.files.length)}</b>
        </span>
        <span>
          组件 <b>{build.profiles.native?.length ? 'full / native' : 'full'}</b>
        </span>
        <SourceStatus build={build} probe={probe} detail />
      </div>
      <Digest value={build.sha256} label="安装包" />
      <NativeLinks build={build} />
    </section>
  )
}

function DiffGroup({ tone, label, items }) {
  const shown = items.slice(0, 200)
  return (
    <details
      className={`diff-group diff-${tone}`}
      open={tone !== 'unchanged' && items.length > 0 && items.length <= 50}
    >
      <summary>
        {label} <b>{count(items.length)}</b>
      </summary>
      {items.length ? (
        <>
          <ul className="diff-list">
            {shown.map((item) => {
              const file = item.after || item
              let size = bytes(file.size)
              if (tone === 'modified') {
                const before = bytes(item.before.size)
                const after = bytes(item.after.size)
                if (item.before.size === item.after.size)
                  size = `${after} · 内容变化`
                else if (before === after)
                  size = `${count(item.before.size)} B → ${count(item.after.size)} B`
                else size = `${before} → ${after}`
              }
              return (
                <li key={file.path}>
                  <code>{file.path}</code>
                  <span>{size}</span>
                </li>
              )
            })}
          </ul>
          {items.length > shown.length && (
            <p className="dim">
              仅显示前 {count(shown.length)} 项，共 {count(items.length)} 项。
            </p>
          )}
        </>
      ) : (
        <p className="dim">无</p>
      )}
    </details>
  )
}

function VersionDiff({ builds, build }) {
  const candidates = useMemo(
    () => builds.filter((b) => b.demo === build.demo),
    [builds, build.demo],
  )
  const other = useMemo(
    () => defaultComparison(candidates, build),
    [candidates, build],
  )
  const [baseSha, setBaseSha] = useState(() => other?.sha256 ?? build.sha256)
  const [compareSha, setCompareSha] = useState(build.sha256)
  const base = candidates.find((b) => b.sha256 === baseSha) || build
  const compare = candidates.find((b) => b.sha256 === compareSha) || build
  const diff = useMemo(() => diffBuilds(base, compare), [base, compare])
  const option = (b) => (
    <option key={b.sha256} value={b.sha256}>
      {b.version} · {b.sha256.slice(0, 10)}
      {b.sha256 === build.sha256 ? ' · 当前' : ''}
      {b.demo ? ' · 示例' : ''}
    </option>
  )
  return (
    <Panel
      title="版本差异"
      id="diff"
      className="diff"
      extra={
        <span>
          {base.version} → {compare.version}
        </span>
      }
    >
      {candidates.length < 2 ? (
        <p className="dim">索引中只有一个同类构建，暂无可比较的另一个版本。</p>
      ) : (
        <>
          <div className="diff-controls">
            <label>
              基准
              <select
                value={base.sha256}
                onChange={(e) => setBaseSha(e.target.value)}
                aria-label="基准版本"
              >
                {candidates.map(option)}
              </select>
            </label>
            <label>
              对比
              <select
                value={compare.sha256}
                onChange={(e) => setCompareSha(e.target.value)}
                aria-label="对比版本"
              >
                {candidates.map(option)}
              </select>
            </label>
          </div>
          <div className="diff-counts" aria-live="polite">
            <span className="diff-added">
              新增 <b>{count(diff.counts.added)}</b>
            </span>
            <span className="diff-removed">
              删除 <b>{count(diff.counts.removed)}</b>
            </span>
            <span className="diff-modified">
              修改 <b>{count(diff.counts.modified)}</b>
            </span>
            <span className="diff-unchanged">
              未变 <b>{count(diff.counts.unchanged)}</b>
            </span>
          </div>
          <DiffGroup tone="added" label="新增文件" items={diff.added} />
          <DiffGroup tone="removed" label="删除文件" items={diff.removed} />
          <DiffGroup tone="modified" label="修改文件" items={diff.modified} />
          <DiffGroup tone="unchanged" label="未变文件" items={diff.unchanged} />
        </>
      )}
    </Panel>
  )
}

function Groups({ build, selected, groups, storage, onGroups, onApply }) {
  const [name, setName] = useState('')
  const [note, setNote] = useState('')
  const known = useMemo(
    () => new Set(build.files.map((file) => file.path)),
    [build],
  )
  function save(event) {
    event.preventDefault()
    const trimmed = name.trim()
    if (!storage) {
      setNote('浏览器本地存储不可用，分组无法保存。')
      return
    }
    if (!trimmed) {
      setNote('请输入分组名称。')
      return
    }
    if (!selected.length) {
      setNote('请先勾选要保存的文件。')
      return
    }
    const next = upsertGroup(groups, {
      name: trimmed,
      files: selected.map((file) => file.path),
      version: build.version,
      sha256: build.sha256,
    })
    if (!writeGroups(storage, next)) {
      setNote('无法写入本地存储（可能被禁用或空间不足），分组未保存。')
      return
    }
    onGroups(next)
    setName('')
    setNote(`已保存分组「${trimmed}」：${count(selected.length)} 项。`)
  }
  function apply(group) {
    const available = group.files.filter((path) => known.has(path))
    const missing = group.files.length - available.length
    onApply(available)
    setNote(
      available.length
        ? `已应用分组「${group.name}」：${count(available.length)} 项${missing ? `，忽略 ${count(missing)} 项（当前版本不存在）` : ''}。`
        : `分组「${group.name}」的 ${count(group.files.length)} 项在当前版本中都不存在。`,
    )
  }
  function remove(group) {
    const next = removeGroup(groups, group.name)
    if (!writeGroups(storage, next)) {
      setNote('无法写入本地存储，分组未删除。')
      return
    }
    onGroups(next)
    setNote(`已删除分组「${group.name}」。`)
  }
  return (
    <div className="groups" aria-label="自定义分组">
      <div className="group-chips">
        <span className="dim">分组</span>
        {groups.length ? (
          groups.map((group) => (
            <span className="group-chip" key={group.name}>
              <button
                type="button"
                onClick={() => apply(group)}
                title={`保存于 ${group.version ?? '未知版本'}${group.sha256 ? ` · ${group.sha256.slice(0, 12)}` : ''} · ${group.files.length} 项`}
              >
                {group.name} <b>{count(group.files.length)}</b>
              </button>
              <button
                type="button"
                aria-label={`删除分组 ${group.name}`}
                title="删除分组"
                onClick={() => remove(group)}
              >
                [x]
              </button>
            </span>
          ))
        ) : (
          <span className="dim">暂无分组</span>
        )}
      </div>
      <form className="group-save" onSubmit={save}>
        <input
          type="text"
          value={name}
          maxLength={MAX_GROUP_NAME}
          placeholder="分组名称"
          aria-label="分组名称"
          spellCheck="false"
          autoComplete="off"
          onChange={(e) => setName(e.target.value)}
        />
        <button
          type="submit"
          disabled={!storage || !selected.length || !name.trim()}
        >
          保存当前选择
        </button>
      </form>
      <p className="dim">
        {storage
          ? '分组保存在此浏览器，按文件路径记录；应用时只选择当前版本中存在的文件。'
          : '浏览器本地存储不可用，分组无法保存。'}
      </p>
      {note && (
        <p className="group-note" role="status" aria-live="polite">
          {note}
        </p>
      )}
    </div>
  )
}

function downloadJson(name, text) {
  const url = URL.createObjectURL(
    new Blob([text], { type: 'application/json' }),
  )
  const link = document.createElement('a')
  link.href = url
  link.download = name
  document.body.append(link)
  link.click()
  link.remove()
  setTimeout(() => URL.revokeObjectURL(url), 1000)
}

function SharePanel({ build, paths, selected, share }) {
  const [copy, setCopy] = useState('')
  const [exported, setExported] = useState('')
  const copyTimer = useRef()
  const exportTimer = useRef()
  useEffect(() => {
    setCopy('')
  }, [share.href])
  useEffect(
    () => () => {
      clearTimeout(copyTimer.current)
      clearTimeout(exportTimer.current)
    },
    [],
  )
  async function copyLink() {
    try {
      await navigator.clipboard.writeText(share.href)
      setCopy('已复制分享链接')
    } catch {
      setCopy('复制失败，请手动复制下方链接')
    }
    clearTimeout(copyTimer.current)
    copyTimer.current = setTimeout(() => setCopy(''), 2400)
  }
  function exportJson() {
    const manifest = exportManifest(build, paths)
    if (!manifest.files.length) {
      setExported('没有可导出的文件')
      return
    }
    const name = manifestName(build)
    downloadJson(name, `${JSON.stringify(manifest, null, 2)}\n`)
    setExported(`已导出 ${name}（${count(manifest.files.length)} 项）`)
    clearTimeout(exportTimer.current)
    exportTimer.current = setTimeout(() => setExported(''), 4000)
  }
  const total = share.included.length + share.omitted
  return (
    <Panel
      title="分享与导出"
      id="share"
      className="share"
      extra={
        <span>
          {selected.length ? `已选 ${count(selected.length)} 项` : '当前文件'}
        </span>
      }
    >
      <div className="share-row">
        <button type="button" onClick={copyLink} disabled={!share.href}>
          复制分享链接
        </button>
        <span role="status" aria-live="polite">
          {copy}
        </span>
        <p className="dim">
          链接包含当前版本与已勾选文件；未勾选时只包含版本。打开链接会自动恢复选择。
        </p>
        {share.omitted > 0 && (
          <p className="share-warn" role="alert">
            已选 {count(total)} 项，分享链接上限为 {MAX_SHARE_FILES} 项 /{' '}
            {MAX_SHARE_QUERY} 字符，仅包含前 {count(share.included.length)} 项；其余{' '}
            {count(share.omitted)} 项不会恢复。
          </p>
        )}
        <code className="share-url">{share.href}</code>
      </div>
      <div className="share-row">
        <button type="button" onClick={exportJson} disabled={!paths.length}>
          导出 JSON 清单
        </button>
        <span role="status" aria-live="polite">
          {exported}
        </span>
        <p className="dim">
          包含 version、sha256 与每个文件的 path / sha256 / size；未勾选时导出当前预览文件。
        </p>
      </div>
    </Panel>
  )
}

function Command({ label, value, id }) {
  return (
    <div className="command" id={id}>
      <div>
        {label}
        <Copy value={value} label={`${label}命令`} />
      </div>
      <code>
        {value.length > 512
          ? value
          : value
              .split(/( +)/)
              .map((part, i) =>
                part.startsWith(' ') ? part : <span key={i}>{part}</span>,
              )}
      </code>
    </div>
  )
}

function Guide({ build, paths }) {
  const [offline, setOffline] = useState(false)
  const canDownload = !build.demo && !!safeSource(build.source_url)
  const local = offline || !canDownload
  const version = selector(build)
  const mode = local ? '--offline' : '--remote'
  return (
    <Panel
      title="命令行"
      id="guide"
      className="guide"
      extra={
        <div className="segments" aria-label="命令来源">
          <button
            aria-pressed={!local}
            disabled={!canDownload}
            onClick={() => setOffline(false)}
          >
            在线
          </button>
          <button aria-pressed={local} onClick={() => setOffline(true)}>
            离线
          </button>
        </div>
      }
    >
      {build.demo && (
        <Command
          label="生成示例"
          value={`python3 fixtures/make_deb.py linuxqq.deb --version ${build.version}`}
        />
      )}
      {local && (
        <Command label="导入 DEB" value="lqpm import ./linuxqq.deb --offline" />
      )}
      <Command label="查看清单" value={`lqpm files ${version} ${mode}`} />
      <Command
        label="安装组件"
        value={`lqpm install ${version} ${mode} --profile ${build.profiles.native?.length ? 'native' : 'full'}`}
      />
      {paths.length > 0 && (
        <Command
          id="get-command"
          label="导出所选文件"
          value={
            paths.length === 1 && !paths[0].startsWith('-')
              ? `lqpm get ${version} ${quote(paths[0])} ${mode}`
              : `lqpm get ${version} ${mode} -- ${paths.map(quote).join(' ')}`
          }
        />
      )}
      <p className="hint">
        {local ? '文件路径相对于 /opt/QQ/。' : '首次获取文件时会下载完整 DEB。'}
      </p>
    </Panel>
  )
}

const FileRow = React.memo(function FileRow({
  file,
  active,
  select,
  checked,
  toggle,
}) {
  return (
    <div className="file-item">
      <label className="file-check">
        <input
          type="checkbox"
          aria-label={`选择 ${file.path}`}
          checked={checked}
          tabIndex={active ? 0 : -1}
          onFocus={() => select(file.path)}
          onChange={() => toggle(file.path)}
        />
      </label>
      <button
        className="file-row"
        aria-pressed={active}
        tabIndex={active ? 0 : -1}
        onClick={() => select(file.path)}
      >
        <span className="path">
          <span aria-hidden="true">{active ? '>' : ' '}</span>
          {file.path}
        </span>
        <span>{bytes(file.size)}</span>
        <span className={file.executable ? 'executable' : ''}>
          {file.executable ? 'EXEC' : 'FILE'}
        </span>
      </button>
    </div>
  )
})

// This subtree is keyed by the resolved build, including changes via version search.
function BuildView({ build, probe, builds, restore }) {
  const [query, search] = useState('')
  const [active, select] = useState('')
  const [nativeOnly, setNativeOnly] = useState(false)
  const [checked, setChecked] = useState(() => {
    if (restore?.sha256 !== build.sha256) return new Set()
    const known = new Set(build.files.map((f) => f.path))
    return new Set(restore.files.filter((path) => known.has(path)))
  })
  const [storage] = useState(() => getStorage())
  const [groups, setGroups] = useState(() => readGroups(storage))
  const native = useMemo(() => new Set(build.profiles.native), [build])
  const total = nativeOnly ? native.size : build.files.length
  const files = useMemo(() => {
    const text = query.trim().toLowerCase()
    return build.files.filter(
      (f) =>
        (!nativeOnly || native.has(f.path)) &&
        f.path.toLowerCase().includes(text),
    )
  }, [build, nativeOnly, native, query])
  const file = files.find((f) => f.path === active) || files[0]
  const selected = useMemo(
    () => build.files.filter((f) => checked.has(f.path)),
    [build, checked],
  )
  const size = selected.reduce((sum, f) => sum + f.size, 0)
  const hidden =
    selected.length - files.filter((f) => checked.has(f.path)).length
  // Without checkmarks the preview remains the single export target.
  const single = selected.length ? null : file
  const paths = useMemo(
    () => (single ? [single.path] : selected.map((f) => f.path)),
    [single, selected],
  )
  const selectedPaths = useMemo(() => selected.map((f) => f.path), [selected])
  const share = useMemo(
    () => shareLink(build, selectedPaths, window.location.href),
    [build, selectedPaths],
  )
  // Keep the address bar shareable without adding history entries. The hash
  // (section anchors) is left alone; copied links drop it.
  useEffect(() => {
    try {
      const url = new URL(window.location.href)
      const next = share.query ? `?${share.query}` : ''
      if (url.search === next) return
      url.search = next
      window.history.replaceState(window.history.state, '', url)
    } catch {
      // History may be unavailable in embedded contexts; sharing still works.
    }
  }, [share.query])
  const toggle = useCallback((path) => {
    setChecked((prev) => {
      const next = new Set(prev)
      if (next.has(path)) next.delete(path)
      else next.add(path)
      return next
    })
  }, [])
  function add(paths) {
    setChecked((prev) => {
      const next = new Set([...prev, ...paths])
      return next.size === prev.size ? prev : next
    })
  }
  const table = useRef(null)
  useEffect(() => {
    table.current.scrollTop = 0
  }, [files])
  function navigate(e) {
    const row = e.target.closest('.file-item')
    if (!row) return
    const next = {
      ArrowDown: row.nextElementSibling,
      ArrowUp: row.previousElementSibling,
      Home: e.currentTarget.querySelector('.file-item'),
      End: e.currentTarget.lastElementChild,
    }[e.key]
    if (!next?.classList?.contains('file-item')) return
    e.preventDefault()
    const target = next.querySelector(
      e.target.type === 'checkbox' ? 'input' : '.file-row',
    )
    target.focus({ preventScroll: true })
    next.scrollIntoView({ block: 'nearest' })
    if (target.type !== 'checkbox') target.click()
  }
  return (
    <>
      <Guide build={build} paths={paths} />
      <div className="column">
        <Package build={build} probe={probe} />
        <VersionDiff builds={builds} build={build} />
        <Panel
          title="文件浏览"
          extra={
            <span>
              {count(files.length)} / {count(total)}
            </span>
          }
          className="files"
        >
          <div className="files-tools">
            <Search
              name="搜索文件路径"
              hint="搜索 /opt/QQ/ 下的文件"
              shortcut="/"
              value={query}
              onChange={(value) => {
                search(value)
                select('')
              }}
            />
            <div className="segments" aria-label="文件集合">
              <button
                aria-pressed={!nativeOnly}
                onClick={() => {
                  setNativeOnly(false)
                  select('')
                }}
              >
                全部
              </button>
              <button
                aria-pressed={nativeOnly}
                disabled={!native.size}
                onClick={() => {
                  setNativeOnly(true)
                  select('')
                }}
              >
                native ({native.size})
              </button>
            </div>
          </div>
          <div className="selection-bar">
            <div>
              <button
                disabled={!files.length}
                onClick={() => add(files.map((f) => f.path))}
              >
                全选筛选结果
              </button>
              <button disabled={!native.size} onClick={() => add(native)}>
                选择 native
              </button>
              <button
                disabled={!selected.length}
                onClick={() => setChecked(new Set())}
              >
                清空选择
              </button>
            </div>
            <a href="#export" aria-live="polite">
              已选 {count(selected.length)} 项 · {bytes(size)}
              {hidden > 0 && `（含 ${count(hidden)} 项未显示）`}
              <span>导出 ↓</span>
            </a>
          </div>
          <Groups
            build={build}
            selected={selected}
            groups={groups}
            storage={storage}
            onGroups={setGroups}
            onApply={(paths) => setChecked(new Set(paths))}
          />
          <div className="file-table" ref={table} onKeyDown={navigate}>
            <div className="table-head">
              <span>文件路径</span>
              <span>大小</span>
              <span>类型</span>
            </div>
            {files.length ? (
              files.map((f) => (
                <FileRow
                  key={f.path}
                  file={f}
                  active={file === f}
                  select={select}
                  checked={checked.has(f.path)}
                  toggle={toggle}
                />
              ))
            ) : (
              <p className="empty">没有匹配的文件路径</p>
            )}
          </div>
          {file && (
            <div className="file-detail">
              <code className="selected-path">/opt/QQ/{file.path}</code>
              <Digest value={file.sha256} label="文件" />
            </div>
          )}
        </Panel>
        <SharePanel
          build={build}
          paths={paths}
          selected={selected}
          share={share}
        />
        <ExportFiles
          build={build}
          paths={paths}
          checked={selected.length}
          official={official(build)}
        />
      </div>
    </>
  )
}

const Catalog = React.memo(function Catalog({ builds, moving, children }) {
  const [selected, setSelected] = useState('')
  const [versionQuery, setVersionQuery] = useState('')
  const [arch, setArch] = useState('all')
  // Capture the query before any child can rewrite the address bar, then
  // validate it against the index once builds arrive.
  const [initialSearch] = useState(() =>
    typeof window === 'undefined' ? '' : window.location.search,
  )
  const shared = useMemo(
    () => parseShare(initialSearch, builds),
    [initialSearch, builds],
  )
  const applied = useRef(false)
  const probe = useProbe(builds.some(official))
  const arches = [...new Set(builds.map((b) => b.arch))]
  const filtered = builds.filter(
    (b) =>
      `${b.version} ${b.arch} ${b.sha256}`
        .toLowerCase()
        .includes(versionQuery.trim().toLowerCase()) &&
      (arch === 'all' || b.arch === arch),
  )
  useEffect(() => {
    if (!builds.length || applied.current) return
    applied.current = true
    if (shared.build) setSelected(shared.build.sha256)
  }, [builds.length, shared])
  const current =
    filtered.find((b) => b.sha256 === selected) ||
    (!applied.current &&
      shared.build &&
      filtered.find((b) => b.sha256 === shared.build.sha256)) ||
    filtered[0]
  const restore =
    !applied.current && shared.build && shared.files.length
      ? { sha256: shared.build.sha256, files: shared.files }
      : null
  useEffect(() => {
    if (!builds.length) return
    function shortcut(e) {
      if (
        e.ctrlKey ||
        e.altKey ||
        e.metaKey ||
        e.isComposing ||
        e.target.matches('input:not([type="checkbox"]), select, textarea')
      )
        return
      const key = e.key.toUpperCase()
      if (key !== '/' && key !== 'V') return
      const input = document.querySelector(`input[data-shortcut="${key}"]`)
      if (input) {
        e.preventDefault()
        input.focus()
        input.select()
      }
    }
    window.addEventListener('keydown', shortcut)
    return () => window.removeEventListener('keydown', shortcut)
  }, [builds.length])
  const masthead = <Masthead moving={moving} build={current} />
  if (!builds.length)
    return (
      <>
        {masthead}
        {children}
      </>
    )
  return (
    <>
      {masthead}
      <div className="catalog" id="catalog">
        <Panel
          title="版本列表"
          className="versions"
          extra={
            <select
              className="arch"
              value={arch}
              onChange={(e) => setArch(e.target.value)}
              aria-label="筛选架构"
            >
              <option value="all">全部架构</option>
              {arches.map((a) => (
                <option key={a}>{a}</option>
              ))}
            </select>
          }
        >
          <Search
            name="搜索版本或架构"
            hint="版本或 SHA-256"
            shortcut="V"
            value={versionQuery}
            onChange={setVersionQuery}
          />
          <div className="build-list">
            {filtered.length ? (
              filtered.map((b) => (
                <button
                  key={b.sha256}
                  className="build-item"
                  aria-pressed={current === b}
                  onClick={() => setSelected(b.sha256)}
                >
                  <span className="pointer" aria-hidden="true">
                    {current === b ? '>' : ' '}
                  </span>
                  <span>
                    <strong>{b.version}</strong>
                    <small>
                      {b.arch} {b.sha256.slice(0, 10)}
                    </small>
                  </span>
                  <span className="build-state">
                    {b.demo ? <em>示例</em> : b === builds[0] && <em>最新</em>}
                    <SourceStatus build={b} probe={probe} />
                  </span>
                </button>
              ))
            ) : (
              <p className="empty">无匹配版本</p>
            )}
          </div>
        </Panel>
        {current ? (
          <BuildView
            build={current}
            key={current.sha256}
            probe={probe}
            builds={builds}
            restore={restore}
          />
        ) : (
          <div id="guide" className="state">
            <p>未找到构建</p>
            <button
              onClick={() => {
                setArch('all')
                setVersionQuery('')
              }}
            >
              [ 重置筛选 ]
            </button>
          </div>
        )}
      </div>
    </>
  )
})

function App() {
  const { builds, error, retry } = useRegistry()
  const { moving, green, controls } = useTerminal()
  return (
    <div
      id="top"
      className={`terminal ${green ? 'green' : ''} ${moving ? 'moving' : ''}`}
    >
      <header>
        <div className="wrap bar">
          <a href="#top" className="brand" aria-label="LQPM Registry 首页">
            <b>&gt;_</b> LQPM <span>Registry</span>
          </a>
          <nav>
            {!!builds?.length && (
              <>
                <a href="#catalog">索引</a>
                <a href="#guide">命令行</a>
              </>
            )}
            <a href={indexUrl}>JSON</a>
            <a href={projectUrl}>
              GitHub <span aria-hidden="true">↗</span>
            </a>
          </nav>
          {controls}
        </div>
      </header>
      <main className="wrap">
        <Catalog builds={builds ?? []} moving={moving}>
          {error ? (
            <div role="alert" className="state">
              <p>[ERR] 索引加载失败：{error}</p>
              <button onClick={retry}>[ 重新加载 ]</button>
            </div>
          ) : !builds ? (
            <div className="state" role="status">
              [ ... ] 正在读取索引
            </div>
          ) : (
            !builds.length && <div className="state">暂无构建记录</div>
          )}
        </Catalog>
      </main>
      <footer className="wrap">
        <span>
          Linux QQ Package Manager <span className="dim">非官方项目</span>
        </span>
        <div className="shortcuts">
          <kbd>V</kbd> 版本 <kbd>/</kbd> 文件 <kbd>Esc</kbd> 清空
        </div>
        <a href="#top">返回顶部 ↑</a>
      </footer>
    </div>
  )
}

createRoot(document.getElementById('root')).render(<App />)
