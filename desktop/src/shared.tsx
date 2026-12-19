import { ChevronRight, Search, Waves } from 'lucide-react'
import type { ReactNode } from 'react'
import { states, type Assistant, type Task } from './ipc'

export function Avatar({ a }: { a: Assistant }) {
  return (
    <span className={'avatar' + (a.parentId ? ' branch' : '')} aria-hidden="true">
      {Array.from(a.name)[0]}
    </span>
  )
}

export function Status({ task }: { task: Task }) {
  const replyOnly = task.backend === 'responses' && task.project === false && task.status === 'succeeded'
  return <span className={'badge ' + task.status}>{replyOnly ? '回复已完成' : states[task.status]}</span>
}

export function Empty({ text, children }: { text: string; children?: ReactNode }) {
  return (
    <div className="empty">
      <Waves size={28} />
      <p>{text}</p>
      {children}
    </div>
  )
}

export function SearchBox({
  value,
  change,
  placeholder,
}: {
  value: string
  change: (v: string) => void
  placeholder: string
}) {
  return (
    <label className="search">
      <Search size={16} />
      <input
        type="search"
        aria-label={placeholder}
        value={value}
        placeholder={placeholder}
        onChange={(e) => change(e.target.value)}
      />
    </label>
  )
}

export function PageTitle({
  title,
  subtitle,
  children,
}: {
  title: string
  subtitle: string
  children?: ReactNode
}) {
  return (
    <header className="page-header">
      <div className="grow">
        <h1>{title}</h1>
        <p>{subtitle}</p>
      </div>
      {children}
    </header>
  )
}

export function Jump({ children, onClick }: { children: ReactNode; onClick: () => void }) {
  return (
    <button className="text" onClick={onClick}>
      {children}
      <ChevronRight size={14} />
    </button>
  )
}

// The panorama and its reflected ridges stay local, including on a fresh offline install.
export function Landscape() {
  return (
    <svg className="landscape" aria-hidden="true" viewBox="0 0 710 300" preserveAspectRatio="xMaxYMid slice">
      <defs>
        <linearGradient id="lake" x2="0" y2="1">
          <stop stopColor="#f2f7ee" />
          <stop offset=".58" stopColor="#e4f2e9" />
          <stop offset="1" stopColor="#9fcebf" />
        </linearGradient>
        <linearGradient id="pines" x2=".1" y2="1">
          <stop stopColor="#376e66" />
          <stop offset="1" stopColor="#87b7a7" />
        </linearGradient>
        <path
          id="mist"
          d="M0 181 70 144 122 150 170 139 226 155 303 100 313 103 327 88 346 107 369 110 393 137 424 119 442 124 474 83 494 76 509 57 538 83 555 92 583 111 622 119 648 144 680 133 710 158V181Z"
        />
        <path
          id="ridge"
          d="M105 185 208 173 298 144 336 147 365 127 380 134 427 167 459 158 499 130 516 126 579 84 593 90 601 86 615 100 645 128 682 139 710 116V185Z"
        />
        <path id="shore" d="M449 185 517 178 565 164 580 163 629 142 676 102 710 85V185Z" />
        <g id="reed" fill="#31685f">
          <path d="M0 0l-2-35L0-56 2-32Z" />
          <path d="M-1-49-9-35-3-36-13-23-5-25-15-12 0-17 12-13 6-25 10-23 3-36 8-35Z" />
        </g>
      </defs>
      <rect width="710" height="300" fill="url(#lake)" />
      <circle cx="415" cy="84" r="39" fill="#efb584" />
      <g fill="none" stroke="#fff" opacity=".62">
        <circle cx="415" cy="84" r="45" />
        <circle cx="415" cy="84" r="52" />
      </g>
      <use href="#mist" fill="#bed7c9" />
      <use href="#ridge" fill="#8fbbaa" />
      <use href="#shore" fill="url(#pines)" />
      <g opacity=".25" transform="translate(0 370) scale(1 -1)">
        <use href="#mist" fill="#d4e2d7" />
        <use href="#ridge" fill="#76a493" />
        <use href="#shore" fill="#396c62" />
      </g>
      <g opacity=".68" fill="none" stroke="#fcfff5" strokeLinecap="round">
        <path d="M93 183H532M295 191H552M419 200H500M213 215H388M511 223H691M396 235H567M121 249H324M485 267H622" />
        <path strokeWidth="2" d="M383 196H437M414 205H458M392 219H424M252 229H301M523 247H582" />
        {[17, 39, 77, 114, 148].map((r) => (
          <ellipse key={r} cx="425" cy="252" rx={r} ry={r / 5.8} />
        ))}
      </g>
      <g fill="none" stroke="#426b5f" strokeWidth="1.5" strokeLinecap="round">
        <path d="M287 61q7 0 11 5 3-7 11-9M335 45q6 0 8 4 3-5 8-6M325 74q5-1 8 3 2-5 8-6" />
      </g>
      <path fill="#33685f" d="M520 300 585 276 619 261 659 248 680 237 710 230V300Z" />
      {Array.from({ length: 22 }, (_, i) => (
        <use
          key={i}
          href="#reed"
          transform={`translate(${585 + i * 6} ${279 - i * 2.1}) scale(${0.28 + i * 0.037 + (i % 4) * 0.19})`}
        />
      ))}
    </svg>
  )
}
