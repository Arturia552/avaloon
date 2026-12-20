const $ = selector => document.querySelector(selector)
const many = (n, draw) => Array.from({length:n}, (_,i) => draw(i)).join('')
const states = [
  ['待机','Idle','cat'],
  ['思考','Thinking','skill'],
  ['派工','Dispatch','branch'],
  ['并行执行','Parallel','parallel'],
  ['汇聚','Merge','merge'],
  ['等待确认','Waiting','waiting'],
  ['完成','Complete','resolveCheck'],
  ['异常','Error','error']
]
const reduce = matchMedia('(prefers-reduced-motion: reduce)')
const art = $('#art')
const {head,orb,whiskers,tail} = brand
const cat = `
  <g id="body" fill="#0d1019">
    <path d="${brand.body}"/>
    <path id="tail" d="${tail}" fill="none" stroke="#0d1019" stroke-width="89" stroke-linecap="round" pathLength="1"/>
  </g>
  <g id="face">
    <path id="head" fill="#0d1019" d="${head}"/>
    <g id="features">
      <path fill="#0d1019" d="${whiskers}"/>
      <path fill="currentColor" d="${brand.nose}"/>
      <g id="eyes">
        <path fill="currentColor" d="${brand.eyes}"/>
        <g fill="#0d1019" transform="rotate(13 426 355)">
          <ellipse cx="426" cy="354" rx="13" ry="35"/>
          <ellipse cx="583" cy="355" rx="9" ry="28"/>
        </g>
      </g>
    </g>
  </g>`
$('#logo').innerHTML = cat.replace(/ id="\w+"/g,'')
const nodes = [[-222,-44,'fileCode'],[-153,61,'terminal'],[163,-62,'search'],[231,43,'review']]

function ribbon(side) {
  return `<g transform="scale(${side} 1)" fill="none">
    ${many(19, i => `<path d="M25 27C210 ${150-i*8} 340 ${-180+i*16} 518 ${-30+i*3}S755 65 960 0"
      stroke="url(#silk)" stroke-width="${i%6 ? .8 : 1.3}" opacity="${i%6 ? .34 : .6}"/>`)}
    <path d="M102 48C293 135 384 -127 572 -41S790 80 950 -10" stroke="url(#silk)" stroke-dasharray="2 6"/>
    <g fill="var(--teal)">
      <circle cx="324" cy="-6" r="3.3"/><circle cx="485" cy="37" r="2.3"/>
      <circle cx="178" cy="50" r="2.2"/><circle cx="270" cy="-61" r="1.8"/>
      <circle cx="398" cy="83" r="1.6"/>
    </g>
  </g>`
}

art.innerHTML = `
  <defs>
    <linearGradient id="silk"><stop stop-color="var(--thread)" stop-opacity="0"/><stop offset=".5" stop-color="var(--thread)"/><stop offset="1" stop-color="var(--thread)" stop-opacity=".55"/></linearGradient>
    <radialGradient id="shade"><stop stop-color="#174c45" stop-opacity=".28"/><stop offset="1" stop-color="#247c74" stop-opacity="0"/></radialGradient>
    <linearGradient id="strand" x2="1" y2="1"><stop stop-color="#8beed4"/><stop offset=".46" stop-color="#22c5a8"/><stop offset="1" stop-color="#448baf"/></linearGradient>
  </defs>
  <g id="ribbons">${ribbon(-1)}${ribbon(1)}</g>
  <g stroke="var(--thread)" fill="none">
    <circle r="128" stroke-dasharray="2 6" opacity=".5"/>
    <circle r="110" opacity=".23"/>
    <ellipse cy="101" rx="119" ry="14" opacity=".45"/>
    <ellipse cy="101" rx="89" ry="9" opacity=".5"/>
  </g>
  <ellipse fill="url(#shade)" cx="0" cy="102" rx="103" ry="10"/>
  <g id="sparks" fill="var(--teal)">
    ${[[-126,-58,1.35],[-146,-35,.58],[105,20,.8],[126,-78,.6],[-195,89,.48],[205,-34,1.15],[386,-73,.8],[-382,65,.7]].map(([x,y,s]) => `<path d="${star}" transform="translate(${x} ${y}) scale(${s}) translate(-11.5 -12.5)"/>`).join('')}
  </g>
  <g id="links">
    ${nodes.map(([x,y,icon],i) => `<g>
      <path d="M0 0C${x*.44} ${-y*1.6} ${x*.57} ${y*1.65} ${x} ${y}" pathLength="1" stroke="var(--teal)" stroke-width="1.6" fill="none"/>
      <circle r="4" fill="var(--teal)" stroke="var(--paper)" stroke-width="1.5"/>
      <g><circle r="21" fill="var(--paper)" stroke="var(--teal)"/>
        <circle r="25" fill="none" stroke="var(--teal)" stroke-width="2.5" stroke-linecap="round" pathLength="1"/>
        <g transform="translate(-11 -11)">${glyph(icon).replace('<svg ', '<svg width="22" height="22" ')}</g>
      </g>
    </g>`).join('')}
  </g>
  <g id="cat">${cat}</g>
  <g id="core" fill="none" stroke="url(#strand)">
    ${many(12,i => `<ellipse rx="${86-i*3}" ry="${32+i*2}" opacity="${.52+i*.04}" stroke-width="${i%3 ? 1.2 : 2.9}"/>`)}
    <circle r="16" fill="#55eac7" opacity=".15" stroke="none"/>
    <path fill="#87ffe0" stroke="none" d="${star}" transform="scale(1.45) translate(-11.5 -12.5)"/>
  </g>
  <g id="badge">
    <circle r="22" fill="currentColor" stroke="var(--paper)" stroke-width="3"/>
    <path fill="none" stroke="var(--paper)" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round" transform="scale(2.2) translate(-12 -12)" pathLength="1"/>
  </g>`

const byId = Object.fromEntries([...art.querySelectorAll('[id]')].map(el => [el.id,el]))
const strands = byId.core.querySelectorAll('ellipse')
const links = [...byId.links.children].map(group => {
  const [path, bead, node] = group.children
  return {path, bead, node, length:path.getTotalLength()}
})
const clamp = n => Math.max(0, Math.min(n,1))
const ease = n => clamp(n)**2 * (3-2*clamp(n))
const transform = (el, value) => el.setAttribute('transform',value)
const fade = (el, value) => el.setAttribute('opacity',value)
const coordinates = shape => shape.match(/\d+/g).map(Number)
const a = coordinates(head), b = coordinates(orb)
function silhouette(t) {
  if (t===0) return head
  if (t===1) return orb
  let i = 0
  return head.replace(/\d+/g, () => {
    const index = i++
    return a[index]*(1-t) + b[index]*t
  })
}

let current = 0, elapsed = 0, morph = 0, startMorph = 0, speed = 1
let phase = 0, angle = 0, flow = 0, tilt = 0, startTilt = 0
let paused = false, playing = false, last, frameId
function draw() {
  const still = reduce.matches
  const time = still ? 4 : elapsed
  const wave = still ? 0 : Math.sin(phase)
  const active = current >= 1 && current <= 4
  const progress = ease(time/.49)
  morph = startMorph + (Number(active)-startMorph)*progress
  const m = morph
  const {body,cat,face,head,features,eyes,tail,core,links,sparks,badge} = byId
  transform(cat, `scale(${.184 + .075*m}) translate(${-610+200*m} ${-578+248*m})`)
  transform(body, `translate(410 330) scale(${1-m*.89}) translate(-410 -330)`)
  fade(body,1-ease(m*1.8))
  transform(tail, `rotate(${wave*3} 690 1080)`)
  tail.style.strokeDasharray = '1'
  tail.style.strokeDashoffset = current === 0 ? 1-ease(time/.67) : 0
  const nod = current === 7 ? 10 : current === 5 ? -8 : 0
  tilt = startTilt + (nod-startTilt)*progress
  transform(face, `translate(0 ${(1-m)*wave*8}) rotate(${tilt} 410 425)`)
  head.setAttribute('d',silhouette(m))
  fade(features,1-ease(m*1.85))
  const blink = still ? 1 : Math.min(1,Math.abs(time%4.8-2.6)*8)
  transform(eyes, `translate(0 375) scale(1 ${.035+.965*blink*(current===0 ? ease(time/.48) : 1)}) translate(0 -375)`)
  fade(sparks,1-m)
  transform(sparks, `translate(0 ${wave*3})`)
  fade(core,ease((m-.3)/.7))
  if (m>0) {
    transform(core, `rotate(${angle}) scale(${m*(1+.045*wave)})`)
    strands.forEach((el,i) => {
      transform(el, `rotate(${i*30+Math.sin(phase+i*.52)*20})`)
    })
  }
  const network = current>=2 && current<=4
  fade(links,Number(network))
  if (network) drawNetwork(time, still)
  const mark = {5:controls.waiting[1], 6:check, 7:controls.error[1]}[current]
  fade(badge, mark ? 1 : 0)
  if (mark) {
    const appear = ease((time-.25)/.32)
    transform(badge,`translate(62 -49) scale(${appear*(1+.13*Math.sin(appear*Math.PI))})`)
    badge.lastElementChild.setAttribute('d',mark)
    badge.lastElementChild.setAttribute('stroke-dasharray',`${ease((time-.45)/.35)} 1`)
  }
}

function drawNetwork(time, still) {
  links.forEach(({path,bead,node,length},i) => {
    const delay = startMorph<1 ? .35 : 0
    const local = time-delay-i*.11
    const merging = current===4
    let reach = current===3 && !delay ? 1 : ease(local/.8)
    if (merging) reach = still ? .73 : 1-ease(local/1.25)
    const end = path.getPointAtLength(reach*length)
    const travel = still ? .58 : (flow+i*.22)%1
    const point = path.getPointAtLength(length*reach*travel)
    path.setAttribute('stroke-dasharray',`${reach} 1`)
    transform(bead,`translate(${point.x} ${point.y})`)
    transform(node,`translate(${end.x} ${end.y}) scale(${ease(reach*1.6)})`)
    const arc = current===3 ? .15+.75*travel : 0
    node.children[1].setAttribute('stroke-dasharray',`${arc} 1`)
    transform(node.children[1],`rotate(${travel*360})`)
  })
}

const stateBar = $('.states')
stateBar.innerHTML = states.map(([title,,icon]) => `<button>${glyph(icon)}${title}</button>`).join('')
const sequence = $('#sequence')
const pause = $('#pause')
function buttonIcon(button,name,label) {
  button.title = label
  button.setAttribute('aria-label',label)
  button.innerHTML = glyph(name)
}
function syncPlayback() {
  buttonIcon(pause,paused?'play':'pause',paused?'继续动画':'暂停动画')
  sequence.innerHTML = playing ? glyph('stop')+'停止流程' : glyph('play')+'播放流程'
  pause.hidden = sequence.hidden = $('#replay').hidden = reduce.matches
  $('#speed').disabled = reduce.matches
}
function selectState(index, auto=false) {
  startMorph = morph
  startTilt = tilt
  current = index
  elapsed = 0
  paused = false
  playing = auto
  const [title,eng] = states[index]
  $('.theatre').dataset.state = eng
  $('#state').textContent = title
  $('#english').textContent = eng
  Array.from(stateBar.children).forEach((el,i) => el.setAttribute('aria-pressed',i===index))
  syncPlayback()
  schedule()
}
function tick(now) {
  const dt = Math.min((now-last)/1000,.075)*speed
  last = now
  elapsed += dt
  phase += dt*2
  angle += dt*(current===3 ? 52 : 24)
  flow += dt*(current===3 ? .75 : .45)
  if (playing && elapsed>2.4) {
    if (current<6) return selectState(current+1,true)
    playing = false
    syncPlayback()
  }
  draw()
  frameId = requestAnimationFrame(tick)
}
function schedule() {
  cancelAnimationFrame(frameId)
  draw()
  last = performance.now()
  if (!paused && !reduce.matches && !document.hidden) frameId = requestAnimationFrame(tick)
}
Array.from(stateBar.children).forEach((button,i) => button.onclick = () => selectState(i))
sequence.onclick = () => {
  if (!playing) return selectState(0,true)
  playing = false
  syncPlayback()
}
pause.onclick = () => {
  paused = !paused
  syncPlayback()
  schedule()
}
$('#replay').onclick = () => {
  morph = current>=4 && current<=6 ? 1 : 0
  selectState(current)
}
$('#speed').onchange = e => {
  speed = Number(e.target.value)
  document.documentElement.style.setProperty('--duration',`${1/speed}`)
}
reduce.onchange = () => selectState(current)
document.addEventListener('visibilitychange',schedule)
selectState(0)
