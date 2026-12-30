import React, { memo, useEffect, useRef, useState } from 'react'
import { Figure } from './figure'

const wordmark = `###         #########    ###########   ####      ####
###        ###     ###   ###      ###  #####    #####
###        ###     ###   ###      ###  ######  ######
###        ###     ###   ###########   ### ###### ###
###        ###  ## ###   ###           ###  ####  ###
###        ###   #####   ###           ###   ##   ###
#########   #########    ###           ###        ###
                   ###`

function Prompt({ moving, version }) {
  const [typed, setTyped] = useState('lqpm list --remote')
  useEffect(() => {
    const commands = ['lqpm list --remote']
    setTyped(commands[0])
    if (!moving || !version) return
    commands.push(
      `lqpm info ${version} --remote`,
      `lqpm files ${version} --remote`,
    )
    let i = 0
    let length = commands[0].length
    let deleting = true
    let timer
    const type = () => {
      length += deleting ? -1 : 1
      setTyped(commands[i].slice(0, length))
      let delay = deleting ? 28 : 75
      if (length === 5) {
        i = (i + 1) % commands.length
        deleting = false
        delay = 220
      } else if (length === commands[i].length) {
        deleting = true
        delay = 3200
      }
      timer = setTimeout(type, delay)
    }
    timer = setTimeout(type, 3200)
    return () => clearTimeout(timer)
  }, [moving, version])
  return (
    <div className="prompt" aria-hidden="true">
      <span>guest@lqpm:~$</span>
      {typed}
      <i />
    </div>
  )
}

export const Masthead = memo(function Masthead({ moving, build }) {
  const ref = useRef(null)
  const [visible, setVisible] = useState(false)
  useEffect(() => {
    let inView = false
    const update = () => setVisible(inView && !document.hidden)
    const observer = new IntersectionObserver((entries) => {
      // Fast resizes can queue both an exit and a re-entry in one callback.
      inView = entries.at(-1).isIntersecting
      update()
    })
    observer.observe(ref.current)
    document.addEventListener('visibilitychange', update)
    return () => {
      observer.disconnect()
      document.removeEventListener('visibilitychange', update)
    }
  }, [])
  return (
    <div className="masthead" ref={ref}>
      <div className="identity">
        <pre className="wordmark" aria-hidden="true">
          {wordmark}
        </pre>
        <h1>
          <span className="sr-only">LQPM </span>Linux QQ 版本索引
        </h1>
      </div>
      <Prompt
        moving={moving && visible}
        version={build?.demo ? null : build?.version}
      />
      <Figure moving={moving && visible} build={build} />
    </div>
  )
})

export function useTerminal() {
  const [reduced, setReduced] = useState(
    () => matchMedia('(prefers-reduced-motion: reduce)').matches,
  )
  const [paused, setPaused] = useState(() => preference('motion') === 'off')
  const [green, setGreen] = useState(() => preference('phosphor') !== 'amber')
  useEffect(() => {
    const media = matchMedia('(prefers-reduced-motion: reduce)')
    const change = () => setReduced(media.matches)
    media.addEventListener('change', change)
    return () => media.removeEventListener('change', change)
  }, [])
  const moving = !paused && !reduced
  return {
    moving,
    green,
    controls: (
      <div className="switches">
        <button
          aria-label="切换磷光配色"
          aria-pressed={green}
          title="切换琥珀色 / 磷绿色"
          onClick={() => {
            preference('phosphor', green ? 'amber' : 'green')
            setGreen(!green)
          }}
        >
          <span className="swatch" />
          {green ? '绿屏' : '琥珀'}
        </button>
        <button
          aria-label="字符动效"
          aria-pressed={moving}
          disabled={reduced}
          title={
            reduced ? '已遵循系统的减弱动态效果设置' : '暂停或播放字符动效'
          }
          onClick={() => {
            preference('motion', moving ? 'off' : 'on')
            setPaused(!paused)
          }}
        >
          动效 <b>{moving ? '开' : '关'}</b>
        </button>
      </div>
    ),
  }
}

function preference(key, value) {
  try {
    if (value) return localStorage.setItem(`lqpm:${key}`, value)
    return localStorage.getItem(`lqpm:${key}`)
  } catch {
    return null
  }
}
