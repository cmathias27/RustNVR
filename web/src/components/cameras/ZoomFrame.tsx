import { Minus, Plus, Scan } from 'lucide-react'
import { useEffect, useRef, type CSSProperties, type ReactNode } from 'react'
import { MAX_ZOOM, NO_ZOOM, panBy, zoomAt, type ZoomView } from '../../lib/control'
import { t } from '../../lib/i18n'

/** One step of the buttons and of a wheel notch. */
const STEP = 1.5
const WHEEL_STEP = 1.2
/** A pointer moved further than this is a drag, not a click. */
const DRAG_PX = 4

/**
 * Digital zoom of a live picture: wheel or pinch around the pointer, drag to
 * move, double click back to the whole picture. Only while `enabled` (on a
 * tile the wheel scrolls the page otherwise). The picture is the browser's
 * own video, enlarged: nothing changes on the server.
 */
export function ZoomFrame({ enabled, view, onView, children }: { enabled: boolean; view: ZoomView; onView: (v: ZoomView) => void; children: ReactNode }) {
  const ref = useRef<HTMLDivElement>(null)
  // Read by the listeners without re-adding them on every change.
  const current = useRef(view)
  current.current = view
  const change = useRef(onView)
  change.current = onView
  const moved = useRef(false)

  useEffect(() => {
    const el = ref.current
    if (!el || !enabled) return
    const box = () => {
      const r = el.getBoundingClientRect()
      return { rect: r, size: { width: r.width, height: r.height } }
    }
    const pointers = new Map<number, { x: number; y: number }>()
    let pinch: number | null = null
    let start: { x: number; y: number } | null = null

    // Not passive: the wheel zooms instead of scrolling the page.
    const onWheel = (e: WheelEvent) => {
      e.preventDefault()
      const { rect, size } = box()
      const factor = e.deltaY < 0 ? WHEEL_STEP : 1 / WHEEL_STEP
      change.current(zoomAt(current.current, factor, { x: e.clientX - rect.left, y: e.clientY - rect.top }, size))
    }
    const onDown = (e: PointerEvent) => {
      // The buttons over the picture (sound, talk, zoom) keep their clicks.
      if (e.target instanceof Element && e.target.closest('button, a')) return
      pointers.set(e.pointerId, { x: e.clientX, y: e.clientY })
      if (pointers.size === 1) {
        start = { x: e.clientX, y: e.clientY }
        moved.current = false
      }
      if (pointers.size === 2) pinch = distance(pointers)
    }
    const onMove = (e: PointerEvent) => {
      const last = pointers.get(e.pointerId)
      if (!last) return
      const { rect, size } = box()
      pointers.set(e.pointerId, { x: e.clientX, y: e.clientY })
      if (start && Math.hypot(e.clientX - start.x, e.clientY - start.y) > DRAG_PX) moved.current = true
      if (pointers.size === 2 && pinch !== null) {
        const d = distance(pointers)
        const [a, b] = [...pointers.values()]
        if (a && b && d > 0) change.current(zoomAt(current.current, d / pinch, { x: (a.x + b.x) / 2 - rect.left, y: (a.y + b.y) / 2 - rect.top }, size))
        pinch = d
      } else if (pointers.size === 1 && current.current.scale > 1) {
        change.current(panBy(current.current, e.clientX - last.x, e.clientY - last.y, size))
      }
    }
    const onUp = (e: PointerEvent) => {
      pointers.delete(e.pointerId)
      if (pointers.size < 2) pinch = null
      if (pointers.size === 0) start = null
    }
    // A drag is not a click: the tile does not open after moving the picture.
    const onClick = (e: MouseEvent) => {
      if (!moved.current) return
      moved.current = false
      e.stopPropagation()
      e.preventDefault()
    }
    const onDouble = (e: MouseEvent) => {
      if (e.target instanceof Element && e.target.closest('button, a')) return
      e.stopPropagation()
      const { rect, size } = box()
      change.current(current.current.scale > 1 ? NO_ZOOM : zoomAt(NO_ZOOM, 2, { x: e.clientX - rect.left, y: e.clientY - rect.top }, size))
    }
    el.addEventListener('wheel', onWheel, { passive: false })
    el.addEventListener('pointerdown', onDown)
    window.addEventListener('pointermove', onMove)
    window.addEventListener('pointerup', onUp)
    window.addEventListener('pointercancel', onUp)
    el.addEventListener('click', onClick, true)
    el.addEventListener('dblclick', onDouble)
    return () => {
      el.removeEventListener('wheel', onWheel)
      el.removeEventListener('pointerdown', onDown)
      window.removeEventListener('pointermove', onMove)
      window.removeEventListener('pointerup', onUp)
      window.removeEventListener('pointercancel', onUp)
      el.removeEventListener('click', onClick, true)
      el.removeEventListener('dblclick', onDouble)
    }
  }, [enabled])

  const zoomed = view.scale > 1
  return (
    <div
      ref={ref}
      // Only the picture is enlarged (the <video>, and what is drawn on it
      // with `data-zoom`): the buttons over it (sound, talk) stay in place.
      className={`relative h-full w-full overflow-hidden [&_[data-zoom]]:origin-top-left [&_[data-zoom]]:[transform:var(--zoom)] [&_video]:origin-top-left [&_video]:[transform:var(--zoom)] ${enabled && zoomed ? 'cursor-grab active:cursor-grabbing' : ''}`}
      style={
        {
          '--zoom': zoomed ? `translate(${view.x}px, ${view.y}px) scale(${view.scale})` : 'none',
          // One finger scrolls the page until the picture is zoomed (pinch zooms it).
          touchAction: enabled ? (zoomed ? 'none' : 'pan-y') : undefined,
        } as CSSProperties
      }
    >
      {children}
    </div>
  )
}

function distance(pointers: Map<number, { x: number; y: number }>): number {
  const [a, b] = [...pointers.values()]
  return a && b ? Math.hypot(a.x - b.x, a.y - b.y) : 0
}

/**
 * − / percentage / + buttons of a zoom; the percentage goes back to the
 * whole picture. Zooms around the centre of the frame `box`.
 */
export function ZoomControls({ view, onView, box, compact = false }: { view: ZoomView; onView: (v: ZoomView) => void; box: () => { width: number; height: number } | null; compact?: boolean }) {
  const step = (factor: number) => {
    const size = box()
    if (size) onView(zoomAt(view, factor, { x: size.width / 2, y: size.height / 2 }, size))
  }
  const btn = `flex items-center justify-center rounded-md disabled:opacity-40 ${compact ? 'size-8 bg-black/55 text-white hover:bg-black/80' : 'size-8 border border-line text-muted hover:text-fg'}`
  return (
    <div role="group" aria-label={t('zoom.digitalZoom')} className="flex items-center gap-1" onClick={(e) => e.stopPropagation()} onKeyDown={(e) => e.stopPropagation()}>
      <button type="button" className={btn} aria-label={t('zoom.zoomOut')} title={view.scale <= 1 ? t('zoom.notZoomed') : t('zoom.zoomOut')} disabled={view.scale <= 1} onClick={() => step(1 / STEP)}>
        <Minus className="size-4" aria-hidden />
      </button>
      <button
        type="button"
        className={`${btn} w-auto min-w-12 px-1.5 font-mono text-xs`}
        aria-label={t('zoom.wholePicture')}
        title={view.scale <= 1 ? t('zoom.help') : t('zoom.wholePicture')}
        disabled={view.scale <= 1}
        onClick={() => onView(NO_ZOOM)}
      >
        {view.scale <= 1 ? <Scan className="size-4" aria-hidden /> : `×${view.scale.toFixed(1)}`}
      </button>
      <button type="button" className={btn} aria-label={t('zoom.zoomIn')} title={view.scale >= MAX_ZOOM ? t('zoom.maximum', { max: MAX_ZOOM }) : t('zoom.zoomIn')} disabled={view.scale >= MAX_ZOOM} onClick={() => step(STEP)}>
        <Plus className="size-4" aria-hidden />
      </button>
    </div>
  )
}
