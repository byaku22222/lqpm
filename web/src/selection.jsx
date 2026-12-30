import React, { useLayoutEffect, useMemo, useRef, useState } from 'react'
import { extractDeb } from './extract'

export const bytes = (n) =>
  n < 1024
    ? `${n} B`
    : n < 1048576
      ? `${(n / 1024).toFixed(1)} KiB`
      : `${(n / 1048576).toFixed(1)} MiB`
export const count = (n) => n.toLocaleString('en-US')

// Match the desktop parser, which is stricter than shell-quoted local paths.
function protocol(build, paths) {
  const limit = '超出协议上限（128 项或 8192 字节）'
  if (paths.length > 128) return { reason: limit }
  const utf8 = new TextEncoder()
  let href = `lqpm://get?version=${build.version}&sha256=${build.sha256.toLowerCase()}`
  for (const path of paths) {
    if (
      /[:\u061c\u200b-\u200f\u2028-\u202e\u2060-\u206f\ufeff]|%[\da-f]{2}/i.test(
        path,
      ) ||
      utf8.encode(path).length > 4096 ||
      path
        .split('/')
        .some(
          (part) =>
            part.startsWith('-') ||
            part.trim() !== part ||
            utf8.encode(part).length > 255,
        )
    )
      return { reason: '所选路径不支持桌面协议' }
    const encoded = encodeURIComponent(path).replace(
      /[!'()*]/g,
      (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`,
    )
    href += `&file=${encoded}`
    if (href.length > 8192) return { reason: limit } // ASCII after encoding
  }
  return { href }
}

const phases = { verify: '校验 DEB', extract: '提取文件', zip: '生成 ZIP' }

function Download({ result }) {
  const link = useRef(null)
  useLayoutEffect(() => {
    const url = URL.createObjectURL(result.blob)
    link.current.href = url
    link.current.click()
    return () => URL.revokeObjectURL(url)
  }, [result])
  return (
    <p role="status">
      已提取 <code>{result.name}</code> ·{' '}
      <a ref={link} download={result.name}>
        再次下载
      </a>
    </p>
  )
}

export function ExportFiles({ build, paths, checked, official }) {
  const [deb, setDeb] = useState(null)
  const [dragging, setDragging] = useState(false)
  const [job, setJob] = useState(null)
  const request = useRef(null)
  const busy = !!job?.phase
  const desktop = useMemo(
    () => (official && paths.length ? protocol(build, paths) : null),
    [official, build, paths],
  )

  // Retain the source file between exports, not the work or output of old targets.
  useLayoutEffect(() => {
    setJob(null)
    return () => request.current?.abort()
  }, [deb, paths])

  function choose(files) {
    if (!files.length) return
    request.current?.abort()
    if (files.length !== 1) {
      setJob({ error: '请一次只选择一个 DEB 安装包。' })
      return
    }
    setDeb(files[0])
    setJob(null)
  }

  async function start() {
    const controller = new AbortController()
    request.current = controller
    const { signal } = controller
    setJob({ phase: 'verify', done: 0, total: deb.size })
    try {
      const result = await extractDeb(deb, build, paths, {
        signal,
        onProgress: (progress) => {
          if (!signal.aborted) setJob(progress)
        },
      })
      if (!signal.aborted) setJob({ result })
    } catch (error) {
      if (!signal.aborted)
        setJob({ error: error.message || '提取失败，请检查安装包。' })
    } finally {
      if (request.current === controller) request.current = null
    }
  }

  return (
    <section id="export" className="export" aria-label="导出文件">
      <div className="export-head">
        <h2>导出文件</h2>
        <span>
          {!paths.length
            ? '请先选择文件'
            : checked
              ? `已选 ${count(checked)} 项`
              : '当前文件'}
          {paths.length === 1 && (
            <>
              {' '}
              · <code>{paths[0]}</code>
            </>
          )}
        </span>
      </div>
      <div className="export-tools">
        <label
          className={`deb-picker${dragging ? ' dragging' : ''}`}
          onDragOver={(e) => {
            e.preventDefault()
            setDragging(true)
          }}
          onDragLeave={() => setDragging(false)}
          onDrop={(e) => {
            e.preventDefault()
            setDragging(false)
            choose(e.dataTransfer.files)
          }}
        >
          <input
            className="sr-only"
            type="file"
            accept=".deb"
            aria-label="选择本地 DEB"
            onChange={(e) => {
              choose(e.target.files)
              e.target.value = ''
            }}
          />
          <span>{deb ? '更换 DEB' : '选择本地 DEB'}</span>
          <span title={deb?.name}>{deb ? deb.name : '或拖放到这里'}</span>
        </label>
        {busy ? (
          <button
            className="extract"
            onClick={() => {
              request.current?.abort()
              setJob({ notice: '已取消提取' })
            }}
          >
            取消提取
          </button>
        ) : (
          <button
            className="extract"
            disabled={!deb || !paths.length}
            onClick={start}
          >
            {paths.length > 1 ? '导出 ZIP' : '导出原文件'}
          </button>
        )}
      </div>
      {busy && (
        <div className="progress">
          <span role="status">{phases[job.phase]}</span>
          <progress
            aria-label={phases[job.phase]}
            max={job.total || 1}
            value={job.total ? job.done : undefined}
          />
          <span>
            {bytes(job.done)}
            {job.total > 0 && ` / ${bytes(job.total)}`}
          </span>
        </div>
      )}
      {job?.error && <p role="alert">{job.error}</p>}
      {job?.notice && <p role="status">{job.notice}</p>}
      {job?.result && <Download result={job.result} />}
      <p className="dim">在浏览器内校验并提取，不上传安装包。</p>
      {paths.length > 0 && (
        <div className="handoff">
          {desktop?.href && (
            <>
              <a href={desktop.href}>用 LQPM 打开 ↗</a>
              <span>
                首次使用请运行 <code>lqpm register-protocol</code>
              </span>
            </>
          )}
          {desktop?.reason && (
            <span>{desktop.reason}，请本地提取或使用命令行。</span>
          )}
          <a href="#get-command">查看并复制命令</a>
        </div>
      )}
    </section>
  )
}
