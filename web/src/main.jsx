import React, { useEffect, useMemo, useState } from 'react'
import { createRoot } from 'react-dom/client'
import './style.css'

const bytes = (n) =>
  Number.isFinite(n)
    ? n < 1024
      ? `${n} B`
      : n < 1048576
        ? `${(n / 1024).toFixed(1)} KiB`
        : `${(n / 1048576).toFixed(1)} MiB`
    : '—'
const quote = (s) => `'${String(s).replaceAll("'", "'\\''")}'`
const safeSource = (value) => {
  try {
    const url = new URL(value)
    return url.protocol === 'https:' && !url.username && !url.password
      ? url.href
      : null
  } catch {
    return null
  }
}
const isHash = (value) =>
  typeof value === 'string' && /^[a-f\d]{64}$/i.test(value)
const validBuild = (b) =>
  b &&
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
  b.profiles &&
  Array.isArray(b.profiles.full)

function Copy({ value, label = '复制' }) {
  const [status, setStatus] = useState('')
  async function copy() {
    try {
      await navigator.clipboard.writeText(value)
      setStatus('已复制')
    } catch {
      setStatus('复制失败，请手动选择')
    }
    setTimeout(() => setStatus(''), 2200)
  }
  return (
    <button className="copy" onClick={copy} aria-label={`${label} ${value}`}>
      {status || label} <span aria-hidden="true">↗</span>
    </button>
  )
}
function Command({ children }) {
  return (
    <div className="command">
      <code>{children}</code>
      <Copy value={children} />
    </div>
  )
}
function State({ icon, title, children, action }) {
  return (
    <div className="state">
      <div className="state-icon">{icon}</div>
      <h3>{title}</h3>
      <p>{children}</p>
      {action}
    </div>
  )
}

function App() {
  const [data, setData] = useState(null)
  const [error, setError] = useState('')
  const [attempt, setAttempt] = useState(0)
  const [selected, setSelected] = useState('')
  const [versionQuery, setVersionQuery] = useState('')
  const [arch, setArch] = useState('all')
  const [fileQuery, setFileQuery] = useState('')
  const [activeFile, setActiveFile] = useState('')

  useEffect(() => {
    const controller = new AbortController()
    setData(null)
    setError('')
    fetch('./api/v1/index.json', { signal: controller.signal })
      .then((r) => {
        if (!r.ok) throw new Error(`HTTP ${r.status}`)
        return r.json()
      })
      .then((json) => {
        if (
          json?.schema !== 1 ||
          !Array.isArray(json.builds) ||
          !json.builds.every(validBuild)
        )
          throw new Error('索引格式不符合 schema 1')
        setData(
          json.builds.sort(
            (a, b) =>
              Number(a.demo) - Number(b.demo) ||
              b.version.localeCompare(a.version, 'en', { numeric: true }),
          ),
        )
        setSelected('')
      })
      .catch((e) => {
        if (e.name !== 'AbortError') setError(e.message)
      })
    return () => controller.abort()
  }, [attempt])
  const builds = data || []
  const arches = [...new Set(builds.map((b) => b.arch))]
  const filtered = builds.filter(
    (b) =>
      `${b.version} ${b.arch} ${b.sha256}`
        .toLowerCase()
        .includes(versionQuery.toLowerCase()) &&
      (arch === 'all' || b.arch === arch),
  )
  const current = filtered.find((b) => b.sha256 === selected) || filtered[0]
  const files = useMemo(
    () =>
      current?.files.filter((f) =>
        f.path.toLowerCase().includes(fileQuery.toLowerCase()),
      ) || [],
    [current, fileQuery],
  )
  const file = files.find((f) => f.path === activeFile) || files[0]
  const source = current && safeSource(current.source_url)
  const native =
    current &&
    Array.isArray(current.profiles.native) &&
    current.profiles.native.length > 0
  const commandVersion = current && (current.demo ? current.version : `${current.version}@${current.sha256.slice(0, 12)}`)
  const selectBuild = (b) => {
    setSelected(b.sha256)
    setFileQuery('')
    setActiveFile('')
  }

  return (
    <>
      <header className="topbar">
        <div className="wrap top-inner">
          <a className="brand" href="#top" aria-label="LQPM Registry 首页">
            <span className="brand-mark">
              L<span>▸</span>
            </span>
            <span>
              LQPM <b>Registry</b>
            </span>
          </a>
          <nav>
            <a href="#catalog">浏览索引</a>
            <a href="#guide">离线指南</a>
            <a className="nav-tag" href="https://github.com/byaku22222/lqpm">
              GitHub ↗
            </a>
          </nav>
        </div>
      </header>
      <main id="top">
        <section className="hero wrap">
          <div className="hero-copy">
            <div className="eyebrow">
              <span className="dot" /> LQPM REGISTRY{' '}
              <span className="eyebrow-line" /> V1
            </div>
            <h1>
              Linux QQ <em>版本索引</em>
            </h1>
            <p>查询 amd64 DEB 的文件清单、组件和 SHA-256。</p>
            <div className="hero-actions">
              <a className="button primary" href="#catalog">
                浏览版本 <span>↘</span>
              </a>
              <a className="text-link" href="./api/v1/index.json">
                JSON 索引 <span>→</span>
              </a>
            </div>
          </div>
          <div className="hero-art" aria-hidden="true">
            <div className="art-top">
              <span>PACKAGE / INDEX</span>
              <span>AMD64</span>
            </div>
            <div className="art-box">
              <div className="art-orbit orbit-one" />
              <div className="art-orbit orbit-two" />
              <div className="cube">
                <span>▦</span>
              </div>
              <span className="art-label label-a">MANIFEST</span>
              <span className="art-label label-b">SHA-256</span>
              <span className="art-label label-c">DEB</span>
            </div>
            <div className="art-bottom">
              <span>LINUX / X86_64</span>
              <span>✳</span>
            </div>
          </div>
        </section>
        <section className="catalog-section" id="catalog">
          <div className="wrap">
            <div className="section-head">
              <div>
                <div className="eyebrow">
                  <span className="dot" /> PACKAGE EXPLORER
                </div>
                <h2>构建与文件</h2>
              </div>
              <div className="section-number">
                INDEX <b>01</b> / 02
              </div>
            </div>
            {error ? (
              <State
                icon="!"
                title="索引暂时无法加载"
                action={
                  <button
                    className="button secondary"
                    onClick={() => setAttempt((x) => x + 1)}
                  >
                    重新加载 ↻
                  </button>
                }
              >
                请检查网络连接或确认部署目录中存在 api/v1/index.json。
                <br />
                <span className="muted">{error}</span>
              </State>
            ) : !data ? (
              <State icon="◌" title="正在读取索引" />
            ) : builds.length === 0 ? (
              <State icon="▤" title="暂无构建记录" />
            ) : (
              <div className="explorer">
                <aside className="sidebar">
                  <div className="sidebar-heading">
                    <div>
                      <span className="mini-label">AVAILABLE BUILDS</span>
                      <h3>
                        版本列表 <span>{filtered.length}</span>
                      </h3>
                    </div>
                  </div>
                  <label className="search">
                    <span>⌕</span>
                    <input
                      value={versionQuery}
                      onChange={(e) => setVersionQuery(e.target.value)}
                      placeholder="版本、架构或 SHA-256"
                      aria-label="搜索版本或架构"
                    />
                  </label>
                  <label className="filter-label">
                    架构{' '}
                    <select
                      value={arch}
                      onChange={(e) => setArch(e.target.value)}
                      aria-label="筛选架构"
                    >
                      <option value="all">全部架构</option>
                      {arches.map((a) => (
                        <option key={a} value={a}>
                          {a}
                        </option>
                      ))}
                    </select>
                  </label>
                  <div className="build-list">
                    {filtered.length ? (
                      filtered.map((b) => (
                        <button
                          key={b.sha256}
                          aria-pressed={current === b}
                          className={`build-item ${current === b ? 'selected' : ''}`}
                          onClick={() => selectBuild(b)}
                        >
                          <span className="build-icon">▦</span>
                          <span className="build-text">
                            <strong>{b.version}</strong>
                            <small>
                              {b.arch} <span>·</span> {b.sha256.slice(0, 10)}
                            </small>
                            {b.demo && (
                              <small className="demo-label">演示</small>
                            )}
                          </span>
                          <span className="item-arrow">↗</span>
                        </button>
                      ))
                    ) : (
                      <div className="list-empty">无匹配版本</div>
                    )}
                  </div>
                  <div className="sidebar-foot">
                    <span className="dot" /> STATIC INDEX <span>SCHEMA 01</span>
                  </div>
                </aside>
                <div className="detail">
                  {current ? (
                    <>
                      <div className="detail-top">
                        <div>
                          <div className="breadcrumb">
                            REGISTRY <span>/</span> BUILD DETAIL
                          </div>
                          <div className="title-row">
                            <h3>{current.version}</h3>
                            <span className="arch-badge">{current.arch}</span>
                            {current.demo && (
                              <span className="demo-badge">演示</span>
                            )}
                          </div>
                        </div>
                      </div>
                      {current.demo && (
                        <div className="demo-notice">
                          <strong>合成测试包</strong> · 文件内容为测试文本，不含
                          QQ 二进制。
                        </div>
                      )}
                      <div className="metrics">
                        <div>
                          <span>PACKAGE SIZE</span>
                          <strong>{bytes(current.size)}</strong>
                        </div>
                        <div>
                          <span>FILES</span>
                          <strong>
                            {current.files.length} <small>个文件</small>
                          </strong>
                        </div>
                        <div>
                          <span>PROFILES</span>
                          <strong>full{native ? ' / native' : ''}</strong>
                        </div>
                        <div>
                          <span>SOURCE</span>
                          {source ? (
                            <a href={source} target="_blank" rel="noreferrer">
                              来源链接 ↗
                            </a>
                          ) : (
                            <strong className="muted">未提供</strong>
                          )}
                        </div>
                      </div>
                      <div className="hash-row">
                        <div>
                          <span className="mini-label">PACKAGE SHA-256</span>
                          <code>{current.sha256}</code>
                        </div>
                        <Copy value={current.sha256} />
                      </div>
                      <p className="source-note">
                        路径相对于 /opt/QQ。摘要由索引器计算。
                      </p>
                      <div className="files-head">
                        <div>
                          <span className="mini-label">CONTENTS</span>
                          <h3>
                            文件浏览{' '}
                            <span>
                              {files.length} / {current.files.length}
                            </span>
                          </h3>
                        </div>
                        <label className="search file-search">
                          <span>⌕</span>
                          <input
                            value={fileQuery}
                            onChange={(e) => {
                              setFileQuery(e.target.value)
                              setActiveFile('')
                            }}
                            placeholder="搜索文件路径"
                            aria-label="搜索文件路径"
                          />
                        </label>
                      </div>
                      <div className="file-table" key={`${current.sha256}:${fileQuery}`}>
                        <div className="table-head">
                          <span>文件路径</span>
                          <span>大小</span>
                          <span>类型</span>
                          <span />
                        </div>
                        {files.length ? (
                          files.map((f, i) => (
                            <button
                              className={`file-row ${file === f ? 'file-active' : ''}`}
                              aria-pressed={file === f}
                              key={`${f.path}-${i}`}
                              onClick={() => setActiveFile(f.path)}
                            >
                              <span className="path">
                                <span className="file-icon">▤</span>
                                {f.path}
                              </span>
                              <span>{bytes(f.size)}</span>
                              <span>{f.executable ? '可执行' : '文件'}</span>
                              <span>↗</span>
                            </button>
                          ))
                        ) : (
                          <div className="list-empty">没有匹配的文件路径。</div>
                        )}
                      </div>
                      {file && (
                        <div className="file-detail">
                          <div>
                            <span className="mini-label">
                              SELECTED FILE / SHA-256
                            </span>
                            <code>{file.sha256}</code>
                          </div>
                          <Copy value={file.sha256} />
                        </div>
                      )}
                    </>
                  ) : (
                    <State icon="⌕" title="没有匹配的构建">
                      调整筛选条件以查看其他版本。
                    </State>
                  )}
                </div>
              </div>
            )}
          </div>
        </section>
        <section className="guide wrap" id="guide">
          <div className="section-head">
            <div>
              <div className="eyebrow">
                <span className="dot" /> OFFLINE WORKFLOW
              </div>
              <h2>离线使用</h2>
            </div>
            <div className="section-number">
              GUIDE <b>02</b> / 02
            </div>
          </div>
          <div className="guide-grid">
            <div className="guide-intro">
              <span className="guide-icon">⌁</span>
              <h3>选择文件集合</h3>
              <p>
                full 保留 /opt/QQ 下的常规文件。native
                只安装当前构建列出的原生组件。
              </p>
              <span className="guide-note">LQPM CLI</span>
            </div>
            <div className="steps">
              <div className="step">
                <span className="step-no">01</span>
                <div>
                  <h4>导入本地软件包</h4>
                  {current?.demo && (
                    <Command>{`python3 fixtures/make_deb.py linuxqq.deb --version ${current.version}`}</Command>
                  )}
                  <Command>lqpm import ./linuxqq.deb --offline</Command>
                </div>
              </div>
              <div className="step">
                <span className="step-no">02</span>
                <div>
                  <h4>查看清单、安装和导出</h4>
                  {current ? (
                    <>
                      <Command>{`lqpm files ${commandVersion}`}</Command>
                      <Command>{`lqpm install ${commandVersion} --profile ${native ? 'native' : 'full'}`}</Command>
                      {file && (
                        <Command>{`lqpm get ${commandVersion} ${quote(file.path)}`}</Command>
                      )}
                    </>
                  ) : (
                    <div className="command disabled">选择构建后显示命令</div>
                  )}
                </div>
              </div>
            </div>
          </div>
        </section>
      </main>
      <footer>
        <div className="wrap footer-inner">
          <a className="brand footer-brand" href="#top">
            <span className="brand-mark">
              L<span>▸</span>
            </span>
            <span>
              LQPM <b>Registry</b>
            </span>
          </a>
          <p>Linux QQ Package Manager · 非官方项目</p>
          <span>PACKAGE INDEX / V1</span>
        </div>
      </footer>
    </>
  )
}

createRoot(document.getElementById('root')).render(<App />)
