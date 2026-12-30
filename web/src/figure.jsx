import React, { memo, useEffect, useState } from 'react'

// Sampled from the penguin, then retouched on a 51 x 34 character grid.
const penguin = [
  '                      MMMMMMMM',
  '                 MWWMMMMMMMMMMMMMM',
  '               WW=WWMMMMMMMMMMMMMMMM',
  '             M===WWWMMMMMMMMMMMMMMMMMM',
  '            W===WWWWMMMMMMMMMMMMMMMMMMMM',
  '           WWWWWWW%@@@@%MMM%@@@@%MMMMMMMM',
  '          MWWWWWW%@@@@@@%M%@@@@@@%MMMMMMMM',
  '         MMMMMMMM@@@..@@@M@@@..@@@MMMMMMMM',
  '         MMMMMMMM@@.@..@@M@@.@@.@@MMMMMMMMM',
  '        MMMMMMMMM@@@...@@M@.@@@@.@MMMMMMMMW',
  '        MMMMMMMMMM%@@@@%MMM%@@@@%MMMMMMMMMWM',
  '        MMMMMMMMMMMMWWM++++++MMMMMMMMMMMMMWM',
  '       xxMMMMMMMM+ooOOOOOOOOOooooo+MMMMMMMMxx',
  '      x##xMMMM+ooooOOOOOOOOOOOooooooo+MMMMx#x',
  '      x###xMMM+oo+ooOOOOOOOOoooooo+o++MMMx##x',
  '      x######xMMMMMM+ooOOOoooo++MMMMMx######x',
  '     MMx#######xxMMMMMMMMMMMMMMMMMxx#######xMM',
  '    MMMMx############xxxxxxxxx############xMMMM',
  '   MWMMMMMx#############################xMMMMMMM',
  '  MWMMMMM=%%xx#######################xx%%=MMMMMWM',
  '  WMMMMMM%@@xxxxxx################xx%%@@@%MMMMMMM',
  ' MMMMMMMM%@@#####x#xxxxxxxxxxx%%%%@@@@@@@@MMMMMMMM',
  ' MMMMMMMM%@@#####x##%@@@@@@@@@@@@@@@@@@@@@MMMMMMMM',
  ' MMMMMMMM%@%########%@@@@@@@@@@@@@@@@@@@@%MMMMMMMM',
  ' MMMM MMM=@@########%@@@@@@@@@@@@@@@@@@@@=MM  MMMM',
  ' MMM   MMM%@%x#####x@@@@@@@@@@@@@@@@@@@@%MM    MM',
  '        MMM%@@@@@@@@@@@@@@@@@@@@@@@@@@@%WMM',
  '         MMM%@@@@@@@@@@@@@@@@@@@@@@@@@%WMW',
  '        oo+MM=%@@@@@@@@@@@@@@@@@@@@@%=M+ooo',
  '      +oOOOO+MM=%@@@@@@@@@@@@@@@@@%=M++oOOOo+',
  '      +OOOOOOOo+M==%@@@@@@@@@@@%%=M+ooOOOOOo+',
  '      +oOOOOOOOoo++MMMMMMMMMMMMM++oooOOOOOOo+',
  '       ++ooooooooo+++++     +++++ooooooooo++',
  '          ++++++++++           ++++++++++',
]

const ink = {
  M: '#4c6668',
  W: '#758c92',
  '=': '#aac0c3',
  '.': '#07090a',
  '@': '#f4fff9',
  '%': '#c3dfdd',
  '#': '#ff504f',
  x: '#ba323c',
  O: '#ffdf86',
  o: '#ffb732',
  '+': '#ec8326',
}

function typeset(line) {
  // Position runs by column; SVG whitespace folding otherwise shifts the silhouette.
  return Array.from(line.matchAll(/(\S)\1*/g), ({ 0: run, index }) => {
    const color = ink[run[0]]
    return (
      <tspan key={index} x={32 + index * 3.36} fill={color} stroke={color}>
        {run}
      </tspan>
    )
  })
}

const portrait = penguin.map(typeset)
const openEye = ['@@..@@@@', '@.@..@@@', '@@...@@@'].map((eye, i) => {
  const row = penguin[7 + i]
  return typeset(row.slice(0, 26) + eye + row.slice(34))
})

function Penguin({ moving }) {
  const [open, setOpen] = useState(false)
  useEffect(() => {
    if (!moving) return
    const timer = setTimeout(() => setOpen(!open), open ? 2400 : 1600)
    return () => clearTimeout(timer)
  }, [moving, open])
  return (
    <g
      className="penguin"
      fontSize="5.6"
      fontWeight="bold"
      strokeWidth=".32"
      textRendering="geometricPrecision"
    >
      {portrait.map((row, i) => (
        <text key={i} y={36 + i * 5}>
          {(moving && open && openEye[i - 7]) || row}
        </text>
      ))}
    </g>
  )
}

export const Figure = memo(function Figure({ moving, build }) {
  const serial = build?.demo ? 'DEMO' : build?.version
  return (
    <div
      className="figure"
      role="img"
      aria-label="开窗包装盒里的 ASCII QQ 企鹅"
    >
      <svg
        viewBox="0 0 328 300"
        aria-hidden="true"
        className={moving ? 'playing' : ''}
      >
        <defs>
          <pattern
            id="hatch"
            width="5"
            height="5"
            patternUnits="userSpaceOnUse"
          >
            <path d="M0 5 5 0" stroke="currentColor" strokeWidth="1" />
          </pattern>
          <clipPath id="glass">
            <rect x="12" y="17" width="210" height="196" rx="12" />
          </clipPath>
        </defs>
        <g transform="translate(17 28) skewY(4)">
          {/* Folded lid and spine */}
          <path fill="var(--paper)" d="M0 0 59 -26H293L234 0Z" />
          <path fill="url(#hatch)" d="M4 -1 59 -25H287L233 -1Z" />
          <path fill="currentColor" d="M85 0 95 -5H139L149 0Z" />
          <g transform="translate(234 0) skewY(-24)">
            <rect width="59" height="248" fill="var(--spine)" />
            <rect
              x="6"
              y="6"
              width="47"
              height="236"
              stroke="currentColor"
              fill="none"
            />
            <text
              x="30"
              y="26"
              fontSize="14"
              textAnchor="middle"
              fill="currentColor"
            >
              .deb
            </text>
            <text
              transform="translate(17 48) rotate(90)"
              fontSize="38"
              letterSpacing="7"
              fontWeight="bold"
              fill="currentColor"
            >
              LQPM
            </text>
            <rect x="6" y="181" width="47" height="61" fill="url(#hatch)" />
            <rect x="6" y="201" width="47" height="21" fill="var(--spine)" />
            <text
              x="30"
              y="215"
              fontSize="12"
              textAnchor="middle"
              fill="currentColor"
            >
              {build?.arch}
            </text>
          </g>
          {/* Die-cut sleeve and recessed clear window */}
          <rect width="234" height="248" fill="currentColor" />
          <rect
            x="9"
            y="14"
            width="216"
            height="202"
            rx="15"
            fill="var(--spine)"
          />
          <g clipPath="url(#glass)">
            <rect width="234" height="216" fill="var(--window)" />
            <path fill="var(--spine)" d="M0 200 42 187H192L234 200V217H0Z" />
            <ellipse cx="117" cy="201" rx="83" ry="7" fill="var(--window)" />
            <Penguin moving={moving} />
            <path
              className="reflection"
              d="M-106 219 -14 8H3L-89 219ZM-81 219 11 8H16L-76 219Z"
              fill="white"
              opacity=".15"
            />
            <path
              d="M21 54V33Q21 26 28 26H58M212 174V196Q212 203 205 203H185"
              stroke="currentColor"
              opacity=".6"
              fill="none"
            />
          </g>
          <g fill="var(--window)">
            <text
              x="12"
              y="239"
              fontSize="19"
              fontWeight="bold"
              letterSpacing="-1"
            >
              Linux QQ
            </text>
            <text
              x="220"
              y="238"
              fontSize="13"
              textAnchor="end"
              fontWeight="bold"
            >
              {serial}
            </text>
            <path
              d="M11 7H61M172 7H222"
              stroke="var(--window)"
              strokeDasharray="2 3"
            />
          </g>
        </g>
      </svg>
    </div>
  )
})
