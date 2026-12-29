// A continuous wave of colour for the Health page, rendered once and sampled
// by the dot grid. Whole cycles keep the left and right edges aligned.
function ribbons(): HTMLCanvasElement {
  const tile = document.createElement('canvas')
  tile.width = 1536
  tile.height = 512
  const ctx = tile.getContext('2d')
  if (!ctx) return tile
  const glow = ctx.createLinearGradient(0, 0, tile.width, 0)
  for (const [at, colour] of [[0, '#ff449d'], [0.24, '#9a51ff'], [0.46, '#408dff'], [0.68, '#32e5b1'], [0.85, '#7362fd'], [1, '#ff449d']] as const) {
    glow.addColorStop(at, colour)
  }
  ctx.strokeStyle = glow
  ctx.fillStyle = '#070812'
  ctx.fillRect(0, 0, tile.width, tile.height)
  ctx.globalCompositeOperation = 'lighter'
  for (let i = -42; i <= 42; i++) {
    const spread = i / 42
    ctx.globalAlpha = 0.18 + 0.52 * Math.pow(1 - Math.abs(spread), 3)
    ctx.lineWidth = 2.6
    ctx.beginPath()
    for (let x = -4; x <= tile.width + 4; x += 4) {
      const a = x / tile.width * 2 * Math.PI
      const y = 316 + 75 * Math.sin(a * 2 + spread * 0.8) + 32 * Math.cos(a * 3) +
        spread * (108 + 44 * Math.sin(a * 3 + spread))
      if (x === -4) ctx.moveTo(x, y)
      else ctx.lineTo(x, y)
    }
    ctx.stroke()
  }
  return tile
}

/// Seconds for one turn when nothing moves the view.
const TURN = 100
/// How much of a turn the mouse takes the view to either side.
const REACH = 0.16
/// How much of the turn the band shows from side to side.
const SEEN = 0.5
/// Cells from side to side.
const ACROSS = 300
/// Polka's run of colours, top to bottom.
const RUN: [number, [number, number, number]][] = [
  [0, [0xff, 0x4f, 0xa3]],
  [0.42, [0xa5, 0x5c, 0xff]],
  [0.78, [0x3f, 0x7d, 0xff]],
  [1, [0x35, 0xe0, 0xa8]],
]
/// The ways to colour the dots: one colour (the accent), Polka's run, the picture's own colours.
type Mode = 'one' | 'polka' | 'video'

function run(t: number): string {
  let i = RUN.findIndex(stop => t <= stop[0])
  if (i < 1) i = i < 0 ? RUN.length - 1 : 1
  const [from, a] = RUN[i - 1]
  const [to, b] = RUN[i]
  const k = Math.min(1, Math.max(0, (t - from) / (to - from)))
  return `rgb(${a.map((v, c) => Math.round(v + (b[c] - v) * k)).join(',')})`
}

export function mountWorld(frame: HTMLElement): void {
  if (document.getElementById('world')) return
  const canvas = document.createElement('canvas')
  canvas.id = 'world'
  canvas.setAttribute('aria-hidden', 'true')
  frame.prepend(canvas)
  const context = canvas.getContext('2d')
  const small = document.createElement('canvas')
  const reader = small.getContext('2d', { willReadFrequently: true })
  if (!context || !reader) return

  const picture = ribbons()
  const still = window.matchMedia('(prefers-reduced-motion: reduce)').matches
  let wanted = 0
  let offset = 0
  let began = 0
  let shownAt = 0
  let before = 0
  let turned = 0
  let was = false
  let quietAt = 0
  let quietSize = ''
  // The dots take the picture's own colours. (The two other ways stay in the code: one colour, and Polka's run.)
  const mode = 'video' as Mode
  // (In which order the cells come at the start, as a world that loads: each cell's own moment, 0 to 1.)
  let order = new Float32Array(0)

  window.addEventListener('pointermove', event => {
    wanted = (event.clientX / Math.max(1, window.innerWidth) - 0.5) * 2 * REACH
  })

  function draw(now: number): void {
    requestAnimationFrame(draw)
    // The Health page of System has the picture; every other page has quiet dots, a little lighter than the ground, that swell and
    // shrink as slow waves cross them.
    const here = document.querySelector('[data-sub="Health"][aria-selected="true"]') !== null
    if (here !== was) {
      was = here
      shownAt = now
    }
    if (document.hidden) {
      before = 0
      return
    }
    if (!began) began = now
    if (!shownAt) shownAt = now
    const box = canvas.getBoundingClientRect()
    const ratio = Math.min(2, window.devicePixelRatio || 1)
    const width = Math.max(1, Math.round(box.width * ratio))
    const height = Math.max(1, Math.round(box.height * ratio))
    if (canvas.width !== width || canvas.height !== height) {
      canvas.width = width
      canvas.height = height
    }
    if (!here) {
      before = 0
      // (Twenty times a second is plenty for something this slow; with reduced motion it is drawn once and stands.)
      if (now - quietAt < 50 && quietSize === `${width}x${height}`) return
      if (still && quietSize === `${width}x${height}` && quietAt) return
      quietAt = now
      quietSize = `${width}x${height}`
      const side = 26 * ratio
      const time = still ? 0 : (now - began) / 1000
      context!.clearRect(0, 0, width, height)
      context!.fillStyle = getComputedStyle(frame).getPropertyValue('--bg-hover').trim() || '#23262e'
      context!.globalAlpha = 0.6
      context!.beginPath()
      for (let y = 0; y * side < height + side; y++) {
        for (let x = 0; x * side < width + side; x++) {
          // Three slow waves from different sides: where they meet the dots are large, between them only specks.
          const wave = Math.sin(x * 0.31 + time * 0.5) + Math.sin(y * 0.27 - time * 0.37) + Math.sin((x + y) * 0.19 + time * 0.23)
          const radius = side * (0.07 + 0.36 * Math.pow((wave + 3) / 6, 1.6))
          const cx = (x + 0.5 * (y % 2)) * side
          const cy = y * side
          context!.moveTo(cx + radius, cy)
          context!.arc(cx, cy, radius, 0, Math.PI * 2)
        }
      }
      context!.fill()
      context!.globalAlpha = 1
      return
    }
    const healthSize = 'health:' + width + 'x' + height
    if (still && quietSize === healthSize) return
    quietSize = healthSize
    if (before && now - before < 50) return
    const passed = before ? Math.min(0.1, (now - before) / 1000) : 0
    before = now
    // (The same ease whatever the screen's rate: half the way to the mouse in about a quarter second.)
    offset += (wanted - offset) * (1 - Math.exp(-passed * 2.8))
    if (!still) turned += passed / TURN
    const turn = turned + offset
    const loading = still ? 1 : Math.min(1, (now - shownAt) / 1800)

    // The band: SEEN of the turn from side to side, as high as the picture then is, along the bottom (never higher than the canvas).
    const columns = Math.min(ACROSS, Math.max(60, Math.round(box.width / 5)))
    const cell = width / columns
    // The picture fills the page from top to bottom; how much of the turn is seen from side to side follows from the page's shape.
    const rows = Math.max(1, Math.ceil(height / cell))
    const span = Math.min(picture.width * SEEN, (picture.height * columns) / rows)
    if (small.width !== columns || small.height !== rows) {
      small.width = columns
      small.height = rows
    }
    // The part of the long picture in view, laid into one texel a cell (the browser weighs the pixels, so it slides evenly); where
    // the view runs past the right edge the picture begins again.
    const from = (((turn % 1) + 1) % 1) * picture.width
    reader!.imageSmoothingEnabled = true
    reader!.imageSmoothingQuality = 'high'
    const scale = columns / span
    reader!.drawImage(picture, -from * scale, 0, picture.width * scale, rows)
    reader!.drawImage(picture, (picture.width - from) * scale, 0, picture.width * scale, rows)
    const texels = reader!.getImageData(0, 0, columns, rows).data

    if (order.length !== columns * rows) {
      order = new Float32Array(columns * rows)
      // (Tiles of eight cells come together, and those near the middle first.)
      for (let y = 0; y < rows; y++) {
        for (let x = 0; x < columns; x++) {
          const tile = Math.floor(x / 8) * 7919 + Math.floor(y / 8) * 104729
          const noise = ((Math.sin(tile) * 43758.5453) % 1 + 1) % 1
          const far = Math.abs(x / columns - 0.5)
          order[y * columns + x] = Math.min(0.95, far * 1.1 + noise * 0.4)
        }
      }
    }
    context!.clearRect(0, 0, width, height)
    const top = 0
    const accent = getComputedStyle(frame).getPropertyValue('--accent').trim() || '#ff4fa3'
    // The dots change size: a slow wave runs across them (as the mark's dots breathe), on top of the picture's light.
    const beat = still ? 0 : ((now - began) / 1000) * ((Math.PI * 2) / 2.6)
    for (let y = 0; y < rows; y++) {
      // (The band comes out of the dark at its top edge.)
      const rise = 1
      if (mode !== 'video') {
        context!.fillStyle = mode === 'one' ? accent : run(y / Math.max(1, rows - 1))
        context!.beginPath()
      }
      for (let x = 0; x < columns; x++) {
        if (order[y * columns + x] > loading) continue
        const p = (y * columns + x) * 4
        const red = texels[p]
        const green = texels[p + 1]
        const blue = texels[p + 2]
        // (More contrast than the picture has: the dark parts stay dark, the lit ones fill their cells.)
        const light = Math.min(1, Math.max(0, ((red * 0.299 + green * 0.587 + blue * 0.114) / 255 - 0.06) * 1.7))
        // A dot is as large as the picture is bright there, from a speck in the dark to one that grows past its cell into its
        // neighbours; a slow wave runs across them all.
        const wave = 1 + 0.12 * Math.sin(beat - (x + y) * 0.35)
        const part = mode === 'video' ? 0.22 + 0.78 * light : light
        const radius = Math.min(cell * 0.74, (cell / 2) * 1.5 * part * wave * rise)
        if (radius < 0.3 * ratio) continue
        const cx = (x + 0.5) * cell
        const cy = top + (y + 0.5) * cell
        if (mode === 'video') {
          context!.fillStyle = `rgb(${Math.min(255, red * 1.5 + 12) | 0},${Math.min(255, green * 1.5 + 12) | 0},${Math.min(255, blue * 1.5 + 12) | 0})`
          context!.beginPath()
          context!.arc(cx, cy, radius, 0, Math.PI * 2)
          context!.fill()
        } else {
          context!.moveTo(cx + radius, cy)
          context!.arc(cx, cy, radius, 0, Math.PI * 2)
        }
      }
      if (mode !== 'video') context!.fill()
    }
    // Under the page's words (its left part, and its upper rows) the dots are dimmed, so the words read; to the lower right the
    // picture is whole.
    const ground = getComputedStyle(frame).getPropertyValue('--bg').trim() || '#0d0e12'
    const side = context!.createLinearGradient(0, 0, width, 0)
    side.addColorStop(0, ground)
    side.addColorStop(0.45, ground)
    side.addColorStop(0.75, 'transparent')
    context!.globalAlpha = 0.78
    context!.fillStyle = side
    context!.fillRect(0, 0, width, height)
    const above = context!.createLinearGradient(0, 0, 0, height)
    above.addColorStop(0, ground)
    above.addColorStop(0.3, ground)
    above.addColorStop(0.6, 'transparent')
    context!.globalAlpha = 0.6
    context!.fillStyle = above
    context!.fillRect(0, 0, width, height)
    context!.globalAlpha = 1
  }
  requestAnimationFrame(draw)
}
