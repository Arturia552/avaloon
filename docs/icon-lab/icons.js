const ring = 'M21 12A9 9 0 1 1 3 12A9 9 0 1 1 21 12Z'
const star = 'M11.5 4.5C12.6 10.2 13.8 11.4 19.5 12.5C13.8 13.6 12.6 14.8 11.5 20.5C10.4 14.8 9.2 13.6 3.5 12.5C9.2 11.4 10.4 10.2 11.5 4.5Z'
const check = 'M8 12L10.8 14.8L16.5 9'
const icons = Object.assign({}, ...Object.values(groups))
const controls = {
  speed: ['M4 18A9 9 0 1 1 20 18H4ZM12 13L16 8'],
  size: ['M3 8V4H7M17 4H21V8M3 16V20H7M17 20H21V16M9 15L15 9M10 9H15V14'],
  cursor: ['M4 4L20 10L13 13L10 20Z'],
  moon: ['M20.8 14.5A9 9 0 0 1 9.5 3.2A8.5 8.5 0 0 0 20.8 14.5Z'],
  sun: ['M16 12A4 4 0 1 1 8 12A4 4 0 1 1 16 12ZM12 2V4M2 12H4M20 12H22M12 20V22M5 5L6.5 6.5M17.5 17.5L19 19M5 19L6.5 17.5M17.5 6.5L19 5'],
  cat: ['M4 10L4.5 4Q5 2 10 6H14Q19 2 19.5 4L20 10C24 23 0 23 4 10ZM9 12V13M15 12V13'],
  merge: ['M4 5Q9 5 11 9T19 12M4 19Q9 19 11 15T19 12M16 8L20 12L16 16'],
  waiting: [ring, 'M12 7V12L15.5 14'],
  error: [ring, 'M12 7.5V12.5M12 16.5h.1'],
  parallel: ['M4 6H13M18 6H20M4 12H7M12 12H20M4 18H13M18 18H20']
}

function glyph(name) {
  const [base, detail] = controls[name] || icons[name].slice(1)
  const weight = ['more', 'pause'].includes(name) ? 3 : 1.75
  return `<svg class="glyph ${name}" viewBox="0 0 24 24" aria-hidden="true" fill="none"
    stroke="currentColor" stroke-width="${weight}" stroke-linecap="round" stroke-linejoin="round">
    <path pathLength="1" d="${base}"/>${detail ? `<path class="detail" pathLength="1" d="${detail}"/>` : ''}
  </svg>`
}
