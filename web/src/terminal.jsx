import React, { memo, useEffect, useRef, useState } from 'react'

const wordmark = `###         #########    ###########   ####      ####
###        ###     ###   ###      ###  #####    #####
###        ###     ###   ###      ###  ######  ######
###        ###     ###   ###########   ### ###### ###
###        ###  ## ###   ###           ###  ####  ###
###        ###   #####   ###           ###   ##   ###
#########   #########    ###           ###        ###
                   ###`

const width = 122
const height = 34
const frameCount = 168
const ramp = '  .,:;!+x*oO8#%@'
const { sin, cos, sqrt, atan2 } = Math
const tau = Math.PI * 2

// Project the sphere and its tilted rings onto a monospace character grid.
const cells = Array.from({ length: height }, (_, row) =>
  Array.from({ length: width }, (_, col) => {
    const u = (col - (width - 1) / 2) / 23
    const v = (row - (height - 1) / 2) / 14.6
    const x = u * cos(0.28) - v * sin(0.28)
    const y = u * sin(0.28) + v * cos(0.28)
    const radius = x * x + y * y
    const ring = Math.hypot(x, y / 0.205)
    const seed = (row * 71 + col * 937 + col * row * 11) % 127
    if ((radius > 1 || y > 0) && ring > 1.23 && ring < 2.31) {
      const angle = atan2(y / 0.205, x)
      const band =
        ring < 1.41 ? 0.25 : ring < 1.84 ? 0.79 : ring < 1.94 ? 0.02 : 0.49
      return (phase) =>
        band +
        0.12 * cos(47 * ring) +
        0.13 * sin(5 * angle - phase * 2) +
        seed / 840
    }
    if (radius <= 1) {
      const z = sqrt(1 - radius)
      const lat = y - z * 0.2
      const lon = atan2(x, z)
      const light = Math.max(0, 0.54 * z - 0.47 * x - 0.61 * y)
      const rim = Math.pow(radius, 10) * 0.32
      const shade =
        0.08 + 0.68 * light + rim + 0.06 * cos(34 * lat) + seed / 1750
      return (phase) =>
        shade +
        0.09 * sin(lat * 17 + sin(2 * lon - phase)) +
        0.065 * sin(7 * lon - 2 * phase + cos(23 * lat)) +
        0.03 * cos(lon * 16 - 3 * phase)
    }
    if (seed === 7 || seed === 61) {
      return (phase) => 0.24 + 0.16 * sin(phase * 2 + col)
    }
    return null
  }),
)

function sky(tick) {
  const phase = (tick * tau) / frameCount
  const rows = cells.map((row) =>
    row.map((cell) => {
      if (!cell) return ' '
      const level = Math.round(cell(phase) * (ramp.length - 1))
      return ramp[Math.max(0, Math.min(level, ramp.length - 1))]
    }),
  )
  for (const [x, y] of [
    [13, 10],
    [42, 4],
    [105, 24],
    [92, 29],
    [21, 28],
    [112, 5],
  ]) {
    const bright = cos(phase * 3 + x) > 0.65
    rows[y][x] = bright ? '*' : '+'
    if (bright) {
      rows[y][x - 1] = rows[y][x + 1] = '-'
      rows[y - 1][x] = rows[y + 1][x] = '|'
    }
  }
  return rows.map((row) => row.join('')).join('\n')
}

const planetFrames = [sky(0)]

const Planet = memo(function Planet({ moving }) {
  const ref = useRef(null)
  const tick = useRef(0)
  useEffect(() => {
    if (!moving) return
    const timer = setInterval(() => {
      tick.current = (tick.current + 1) % frameCount
      planetFrames[tick.current] ??= sky(tick.current)
      ref.current.textContent = planetFrames[tick.current]
    }, 125)
    return () => clearInterval(timer)
  }, [moving])
  return (
    <pre ref={ref} className="planet" aria-hidden="true">
      {planetFrames[0]}
    </pre>
  )
})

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

export function Masthead({ moving, version }) {
  const ref = useRef(null)
  const [visible, setVisible] = useState(false)
  useEffect(() => {
    let inView = false
    const update = () => setVisible(inView && !document.hidden)
    const observer = new IntersectionObserver(([entry]) => {
      inView = entry.isIntersecting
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
      <Prompt moving={moving && visible} version={version} />
      <div className="sky">
        <Planet moving={moving && visible} />
      </div>
    </div>
  )
}

export function useTerminal() {
  const [reduced, setReduced] = useState(
    () => matchMedia('(prefers-reduced-motion: reduce)').matches,
  )
  const [paused, setPaused] = useState(() => preference('motion') === 'off')
  const [green, setGreen] = useState(() => preference('phosphor') === 'green')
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
          {green ? 'GREEN' : 'AMBER'}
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
          动效 <b>{moving ? 'ON' : 'OFF'}</b>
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
