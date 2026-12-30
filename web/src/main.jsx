import React, { useEffect, useMemo, useRef, useState } from 'react'
import { createRoot } from 'react-dom/client'
import { Masthead, useTerminal } from './terminal'
import './style.css'

const indexUrl = './api/v1/index.json'
const projectUrl = 'https://github.com/byaku22222/lqpm'
const bytes = (n) =>
  n < 1024
    ? `${n} B`
    : n < 1048576
      ? `${(n / 1024).toFixed(1)} KiB`
      : `${(n / 1048576).toFixed(1)} MiB`
const count = (n) => n.toLocaleString('en-US')
const quote = (s) => `'${String(s).replaceAll("'", "'\\''")}'`
const selector = (b) =>
  b.demo ? b.version : `${b.version}@${b.sha256.slice(0, 12)}`
const isHash = (s) => typeof s === 'string' && /^[a-f\d]{64}$/i.test(s)
const validBuild = (b) =>
  b &&
  typeof b.version === 'string' &&
  /^\d+\.\d+\.\d+-\d+$/.test(b.version) &&
  b.arch === 'amd64' &&
  isHash(b.sha256) &&
  Number.isFinite(b.size) &&
  typeof b.demo === 'boolean' &&
  Array.isArray(b.files) &&
  b.files.every(
    (f) =>
      f &&
      typeof f.path === 'string' &&
      Number.isFinite(f.size) &&
      isHash(f.sha256) &&
      typeof f.executable === 'boolean',
  ) &&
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

function Package({ build }) {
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
            {!build.demo && source.origin === 'https://qqdl.gtimg.cn' && (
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
      </div>
      <Digest value={build.sha256} label="安装包" />
    </section>
  )
}

function Command({ label, value }) {
  return (
    <div className="command">
      <div>
        {label}
        <Copy value={value} label={`${label}命令`} />
      </div>
      <code>
        {value
          .split(/( +)/)
          .map((part, i) =>
            part.startsWith(' ') ? part : <span key={i}>{part}</span>,
          )}
      </code>
    </div>
  )
}

function Guide({ build, file }) {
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
      {file && (
        <Command
          label="导出所选文件"
          value={`lqpm get ${version} ${quote(file.path)} ${mode}`}
        />
      )}
      <p className="hint">
        {local ? '文件路径相对于 /opt/QQ/。' : '首次获取文件时会下载完整 DEB。'}
      </p>
    </Panel>
  )
}

const FileRow = React.memo(function FileRow({ file, active, select }) {
  return (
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
  )
})

function Files({
  build,
  query,
  search,
  file,
  files,
  select,
  nativeOnly,
  setNativeOnly,
}) {
  const native = build.profiles.native?.length || 0
  const total = nativeOnly ? native : build.files.length
  const table = useRef(null)
  useEffect(() => {
    table.current.scrollTop = 0
  }, [files])
  function navigate(e) {
    if (!e.target.classList.contains('file-row')) return
    const next = {
      ArrowDown: e.target.nextElementSibling,
      ArrowUp: e.target.previousElementSibling,
      Home: e.currentTarget.querySelector('.file-row'),
      End: e.currentTarget.lastElementChild,
    }[e.key]
    if (!next?.classList?.contains('file-row')) return
    e.preventDefault()
    next.focus({ preventScroll: true })
    next.scrollIntoView({ block: 'nearest' })
    next.click()
  }
  return (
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
          onChange={search}
        />
        <div className="segments" aria-label="文件集合">
          <button
            aria-pressed={!nativeOnly}
            onClick={() => setNativeOnly(false)}
          >
            全部
          </button>
          <button
            aria-pressed={nativeOnly}
            disabled={!native}
            onClick={() => setNativeOnly(true)}
          >
            native ({native})
          </button>
        </div>
      </div>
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
  )
}

const Catalog = React.memo(function Catalog({ builds, moving, children }) {
  const [selected, setSelected] = useState('')
  const [versionQuery, setVersionQuery] = useState('')
  const [arch, setArch] = useState('all')
  const [fileQuery, setFileQuery] = useState('')
  const [activeFile, setActiveFile] = useState('')
  const [nativeOnly, setNativeOnly] = useState(false)
  const arches = [...new Set(builds.map((b) => b.arch))]
  const filtered = builds.filter(
    (b) =>
      `${b.version} ${b.arch} ${b.sha256}`
        .toLowerCase()
        .includes(versionQuery.trim().toLowerCase()) &&
      (arch === 'all' || b.arch === arch),
  )
  const current = filtered.find((b) => b.sha256 === selected) || filtered[0]
  const native = nativeOnly && !!current?.profiles.native?.length
  const files = useMemo(() => {
    if (!current) return []
    const selectedPaths = native && new Set(current.profiles.native)
    const query = fileQuery.trim().toLowerCase()
    return current.files.filter(
      (file) =>
        (!native || selectedPaths.has(file.path)) &&
        file.path.toLowerCase().includes(query),
    )
  }, [current, fileQuery, native])
  const file = files.find((f) => f.path === activeFile) || files[0]
  function selectBuild(build) {
    setSelected(build.sha256)
    setFileQuery('')
    setActiveFile('')
    setNativeOnly(false)
  }
  useEffect(() => {
    if (!builds.length) return
    function shortcut(e) {
      if (
        e.ctrlKey ||
        e.altKey ||
        e.metaKey ||
        e.isComposing ||
        /INPUT|SELECT|TEXTAREA/.test(e.target.tagName)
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
        <div className="column">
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
                    onClick={() => selectBuild(b)}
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
                    {b.demo ? <em>示例</em> : b === builds[0] && <em>最新</em>}
                  </button>
                ))
              ) : (
                <p className="empty">无匹配版本</p>
              )}
            </div>
          </Panel>
          {current && <Guide build={current} file={file} />}
        </div>
        <div className="column">
          {current ? (
            <>
              <Package build={current} />
              <Files
                build={current}
                query={fileQuery}
                search={(q) => {
                  setFileQuery(q)
                  setActiveFile('')
                }}
                file={file}
                files={files}
                select={setActiveFile}
                nativeOnly={native}
                setNativeOnly={(v) => {
                  setNativeOnly(v)
                  setActiveFile('')
                }}
              />
            </>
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
