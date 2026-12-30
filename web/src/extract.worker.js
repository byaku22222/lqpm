import { unpack } from './archive/index.js'

self.onmessage = async ({ data: { file, build, paths } }) => {
  try {
    const result = await unpack(file, build, paths, (progress) => {
      self.postMessage({ progress })
    })
    self.postMessage(result)
  } catch (e) {
    self.postMessage({
      error: /[\u4e00-\u9fff]/.test(e.message)
        ? e.message
        : '读取或解压失败，请检查 DEB 是否完整，或改用 CLI。',
    })
  }
}
