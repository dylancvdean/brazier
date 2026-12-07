import { Info } from 'lucide-react'
import React, { useCallback, useId, useLayoutEffect, useRef, useState } from 'react'
import { createPortal } from 'react-dom'

const MARGIN = 8

/**
 * An (i) mark that shows secondary help on hover or keyboard focus, so a
 * setting's label stays short and the explanation is there when wanted.
 */
export function InfoTip(props: { children: React.ReactNode; label?: string }): React.JSX.Element {
  const id = useId()
  const anchor = useRef<HTMLSpanElement>(null)
  const bubble = useRef<HTMLSpanElement>(null)
  const [open, setOpen] = useState(false)
  const [position, setPosition] = useState<{ left: number; top: number } | null>(null)

  const show = useCallback(() => setOpen(true), [])
  const hide = useCallback(() => {
    setOpen(false)
    setPosition(null)
  }, [])

  useLayoutEffect(() => {
    if (!open || !anchor.current || !bubble.current) return
    const at = anchor.current.getBoundingClientRect()
    const size = bubble.current.getBoundingClientRect()
    const left = Math.min(
      Math.max(MARGIN, at.left + at.width / 2 - size.width / 2),
      window.innerWidth - size.width - MARGIN
    )
    const below = at.bottom + 6
    const top =
      below + size.height > window.innerHeight - MARGIN
        ? Math.max(MARGIN, at.top - 6 - size.height)
        : below
    setPosition({ left, top })
  }, [open])

  return (
    <>
      {/* A span, not a button: inside a <label> a button would become the
          labelled control in place of the field. */}
      <span
        ref={anchor}
        role="img"
        tabIndex={0}
        className="info-tip"
        aria-label={props.label ?? 'More information'}
        aria-describedby={open ? id : undefined}
        onMouseEnter={show}
        onMouseLeave={hide}
        onFocus={show}
        onBlur={hide}
        onKeyDown={(event) => {
          if (event.key !== 'Escape' || !open) return
          // Dismiss only the tip, not the panel behind it.
          event.stopPropagation()
          hide()
        }}
        // Inside a <label>, a click would otherwise focus or toggle the field.
        onClick={(event) => event.preventDefault()}
      >
        <Info size={12} />
      </span>
      {open
        ? createPortal(
            <span
              ref={bubble}
              id={id}
              role="tooltip"
              className="info-tip-bubble"
              style={
                position
                  ? { left: position.left, top: position.top }
                  : { left: 0, top: 0, visibility: 'hidden' }
              }
            >
              {props.children}
            </span>,
            document.body
          )
        : null}
    </>
  )
}
