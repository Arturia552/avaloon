document.querySelectorAll('[data-icon]').forEach(el => el.outerHTML = glyph(el.dataset.icon))
const theme = $('#theme')
function setTheme(dark) {
  document.documentElement.classList.toggle('dark',dark)
  buttonIcon(theme,dark?'sun':'moon',dark?'切换到浅色':'切换到深色')
}
setTheme(matchMedia('(prefers-color-scheme: dark)').matches)
theme.onclick = () => setTheme(!document.documentElement.classList.contains('dark'))

const grid = $('#grid')
const query = $('#query')
const mode = $('#mode')
const categories = $('#categories')
const selected = new Set()
let filter = '全部'
categories.innerHTML = [filter,...Object.keys(groups)].map(name => `<button>${name}</button>`).join('')
function render() {
  const items = Object.entries(groups[filter] || icons)
  const term = query.value.trim().toLowerCase()
  const results = items.filter(([name,[label]]) => (name+label).toLowerCase().includes(term))
  $('#count').textContent = results.length
  $('#empty').hidden = results.length!==0
  Array.from(categories.children).forEach(button => button.setAttribute('aria-pressed',button.textContent===filter))
  grid.dataset.mode = mode.value
  grid.innerHTML = results.map(([name,[label,,,motion]]) => {
    const on = mode.value==='on' || (mode.value==='auto' && selected.has(name))
    return `<button class="sample ${motion}" data-name="${name}" title="${label} / ${name}"
      aria-pressed="${on}" ${mode.value==='off'?'disabled':''}>
      <span>${glyph(name)}</span>${label}</button>`
  }).join('')
}
categories.onclick = e => {
  if (!e.target.matches('button')) return
  filter = e.target.textContent
  render()
}
query.oninput = mode.onchange = render
$('#empty button').onclick = () => {
  query.value = ''
  filter = '全部'
  render()
  query.focus()
}
$('#size').onchange = e => {
  const size = parseInt(e.target.value)
  grid.style.setProperty('--size',size+'px')
  grid.style.setProperty('--weight',size<16 ? 2.1 : size<=18 ? 1.95 : size===20 ? 1.85 : 1.75)
}
grid.onclick = e => {
  const button = e.target.closest('button')
  if (!button) return
  const name = button.dataset.name
  if (mode.value==='auto') {
    if (selected.has(name)) selected.delete(name)
    else selected.add(name)
    button.setAttribute('aria-pressed',selected.has(name))
  }
  button.getAnimations({subtree:true}).forEach(animation => {
    if (animation instanceof CSSAnimation) {
      animation.currentTime = 0
      animation.play()
    }
  })
}
render()
