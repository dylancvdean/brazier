import { LoaderCircle } from 'lucide-react'
import { type FormEvent, useEffect, useState } from 'react'
import { renameDaemon } from '../../api'

/**
 * The name other devices show for this host, for its owner. Paired devices
 * pick up a new name the next time they connect, unless one was typed there.
 */
export function HostName(props: {
  name: string
  /** The owner chose the name; otherwise it is the computer's own. */
  custom: boolean
  onChanged: () => Promise<void>
  onError: (message: string | null) => void
}): React.JSX.Element {
  const [name, setName] = useState(props.name)
  const [working, setWorking] = useState(false)
  useEffect(() => setName(props.name), [props.name])

  async function save(next: string | null): Promise<void> {
    setWorking(true)
    props.onError(null)
    try {
      await renameDaemon(next)
      await props.onChanged()
    } catch (cause) {
      props.onError(cause instanceof Error ? cause.message : String(cause))
    } finally {
      setWorking(false)
    }
  }

  const trimmed = name.trim()
  return (
    <div className="settings-group">
      <div className="section-label">Host name</div>
      <p className="model-help">
        What phones and other computers call this host. They pick up a change the next time they
        connect, unless the host was given a different name on that device.
      </p>
      <form
        className="host-user-rename"
        onSubmit={(event: FormEvent) => {
          event.preventDefault()
          if (trimmed && trimmed !== props.name) void save(trimmed)
        }}
      >
        <input
          aria-label="Host name"
          value={name}
          maxLength={80}
          disabled={working}
          onChange={(event) => setName(event.target.value)}
        />
        <button className="chip-button" type="submit" disabled={working || !trimmed || trimmed === props.name}>
          {working ? <LoaderCircle className="spin" size={13} /> : null}
          Save
        </button>
        {props.custom ? (
          <button className="chip-button subtle" type="button" disabled={working} onClick={() => void save(null)}>
            Use the computer’s name
          </button>
        ) : null}
      </form>
    </div>
  )
}
