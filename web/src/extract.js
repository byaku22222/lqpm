// One worker per job: cancellation also interrupts a busy WASM decoder.
export function extractDeb(file, build, paths, { signal, onProgress } = {}) {
  return new Promise((resolve, reject) => {
    let worker
    function finish(callback, value) {
      signal?.removeEventListener('abort', cancel)
      worker?.terminate()
      callback(value)
    }
    function cancel() {
      finish(reject, new DOMException('已取消提取', 'AbortError'))
    }
    function failed() {
      finish(reject, new Error('浏览器无法运行解包任务，请刷新页面或改用 CLI。'))
    }
    if (signal?.aborted) return cancel()
    try {
      worker = new Worker(new URL('./extract.worker.js', import.meta.url), {
        type: 'module',
      })
      signal?.addEventListener('abort', cancel, { once: true })
      worker.onerror = worker.onmessageerror = failed
      worker.onmessage = ({ data }) => {
        if (data.error) finish(reject, new Error(data.error))
        else if (data.progress) onProgress?.(data.progress)
        else finish(resolve, data)
      }
      worker.postMessage({ file, build, paths })
    } catch {
      failed()
    }
  })
}
