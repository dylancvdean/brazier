import { Trash2 } from 'lucide-react'
import { useState } from 'react'

type Props = {
  /** Names the action and its target, e.g. "Delete this session". */
  label: string
  /** Shown once armed; the second click runs `onConfirm`. */
  confirmLabel?: string
  className?: string
  disabled?: boolean
  onConfirm: () => void
}

/**
 * A delete button that asks before it acts: the first click arms it and shows
 * `confirmLabel`, the second confirms. Moving focus away or Escape disarms it.
 */
export function ConfirmDelete({
  label,
  confirmLabel = 'Delete?',
  className,
  disabled,
  onConfirm
}: Props): React.JSX.Element {
  const [armed, setArmed] = useState(false)
  return (
    <button
      type="button"
      className={[className, armed ? 'confirm-armed' : ''].filter(Boolean).join(' ')}
      disabled={disabled}
      title={armed ? `${label}. This can’t be undone. Click again to confirm.` : label}
      aria-label={armed ? `Confirm: ${label}` : label}
      onBlur={() => setArmed(false)}
      onKeyDown={(event) => {
        // A held key must not arm and then confirm by auto-repeat.
        if (event.repeat && (event.key === 'Enter' || event.key === ' ')) event.preventDefault()
        if (event.key === 'Escape' && armed) {
          event.stopPropagation()
          setArmed(false)
        }
      }}
      onClick={() => {
        if (!armed) {
          setArmed(true)
          return
        }
        setArmed(false)
        onConfirm()
      }}
    >
      <Trash2 size={13} />
      {armed && <span>{confirmLabel}</span>}
    </button>
  )
}
