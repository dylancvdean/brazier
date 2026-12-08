import { LoaderCircle, UserPlus } from 'lucide-react'
import { type FormEvent, useState } from 'react'
import {
  createDaemonUser,
  deleteDaemonUser,
  listDaemonApiClients,
  revokeDaemonApiClient,
  updateDaemonUser,
  type DaemonUser
} from '../../api'
import { deviceCountLabel, removeUserWarning } from './hostUserRules'

function errorText(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause)
}

type Pending =
  | { kind: 'rename'; id: string; name: string }
  | { kind: 'remove'; id: string }
  | { kind: 'revoke'; id: string }
  | { kind: 'agent'; id: string }

/**
 * The people who use this host, for its owner. Each person's chats, memories
 * and files are private to them; nothing here reads another person's data.
 */
export function HostUsers(props: {
  hostName: string
  users: DaemonUser[]
  /** The host's wording for what allowing Agent gives a member. */
  agentAccessWarning: string | null
  loading: boolean
  onChanged: () => Promise<void>
  onError: (message: string | null) => void
}): React.JSX.Element {
  const [name, setName] = useState('')
  const [working, setWorking] = useState<string | null>(null)
  const [pending, setPending] = useState<Pending | null>(null)
  const members = props.users.filter((user) => user.role === 'member')
  const agentWarning =
    props.agentAccessWarning ??
    'Agent and Computer Use run as this host’s own account and can read and change its files, including other people’s data.'

  async function run(key: string, action: () => Promise<unknown>): Promise<void> {
    setWorking(key)
    props.onError(null)
    try {
      await action()
      setPending(null)
      await props.onChanged()
    } catch (cause) {
      props.onError(errorText(cause))
    } finally {
      setWorking(null)
    }
  }

  function add(event: FormEvent): void {
    event.preventDefault()
    const trimmed = name.trim()
    if (!trimmed) return
    void run('add', async () => {
      await createDaemonUser(trimmed)
      setName('')
    })
  }

  function revokeDevices(user: DaemonUser): Promise<void> {
    return run(`revoke:${user.id}`, async () => {
      // Ask again: a device paired since the list was drawn must go too.
      const devices = (await listDaemonApiClients()).filter(
        (client) => client.user_id === user.id && !client.revoked_at
      )
      for (const device of devices) await revokeDaemonApiClient(device.id)
    })
  }

  return (
    <div className="settings-group host-users">
      <div className="section-label">People on {props.hostName}</div>
      <p className="model-help">
        {members.length === 0
          ? 'Only you use this host. Add a person to give them their own private chats, memories and files here; models and settings stay shared.'
          : 'Each person’s chats, memories and files are private to them, including from you. Models and settings are shared. Invite a person’s device below.'}
      </p>

      {props.loading ? (
        <div className="manage-placeholder"><LoaderCircle className="spin" size={16} /> Loading people…</div>
      ) : props.users.length > 0 ? (
        <div className="runtime-list">
          {props.users.map((user) => {
            const devices = user.device_count ?? 0
            const admin = user.role === 'admin'
            const renaming = pending?.kind === 'rename' && pending.id === user.id ? pending : null
            const confirming = pending && pending.kind !== 'rename' && pending.id === user.id ? pending.kind : null
            return (
              <article className="runtime-card" key={user.id}>
                <div className="runtime-card-info">
                  {renaming ? (
                    <form
                      className="host-user-rename"
                      onSubmit={(event) => {
                        event.preventDefault()
                        const next = renaming.name.trim()
                        if (next) void run(`rename:${user.id}`, () => updateDaemonUser(user.id, { name: next }))
                      }}
                    >
                      <input
                        autoFocus
                        maxLength={80}
                        aria-label={`New name for ${user.name}`}
                        value={renaming.name}
                        onChange={(event) => setPending({ ...renaming, name: event.target.value })}
                        onKeyDown={(event) => { if (event.key === 'Escape') setPending(null) }}
                      />
                      <button className="chip-button" type="submit" disabled={working != null || !renaming.name.trim()}>
                        {working === `rename:${user.id}` ? <LoaderCircle className="spin" size={13} /> : null}
                        Save
                      </button>
                      <button className="chip-button subtle" type="button" onClick={() => setPending(null)}>Cancel</button>
                    </form>
                  ) : (
                    <strong>
                      {user.name}
                      {admin ? <span className="installed-badge">Owner · you</span> : null}
                    </strong>
                  )}
                  <span>
                    {deviceCountLabel(devices)}
                    {admin ? ' · can use Agent and manage this host' : ''}
                  </span>
                  {!admin ? (
                    <label className="settings-toggle">
                      <input
                        type="checkbox"
                        checked={user.agent_allowed}
                        disabled={working != null}
                        onChange={() => {
                          if (user.agent_allowed) {
                            void run(`agent:${user.id}`, () => updateDaemonUser(user.id, { agent_allowed: false }))
                          } else setPending({ kind: 'agent', id: user.id })
                        }}
                      />
                      <span>Allow Agent</span>
                    </label>
                  ) : null}
                  {/* Hosts from before this setting leave it out and would ignore a change. */}
                  {user.remote_computer_use === undefined ? null : (
                  <label className="settings-toggle">
                    <input
                      type="checkbox"
                      checked={user.remote_computer_use}
                      disabled={working != null || (!admin && !user.agent_allowed && !user.remote_computer_use)}
                      onChange={(event) =>
                        void run(`computer:${user.id}`, () =>
                          updateDaemonUser(user.id, { remote_computer_use: event.target.checked })
                        )
                      }
                    />
                    <span>
                      Allow remote computer use
                      <small>
                        {admin ? 'Your' : 'Their'} paired devices can control this computer’s screen
                        and browser.{!admin && !user.agent_allowed ? ' Needs Agent.' : ''}
                      </small>
                    </span>
                  </label>
                  )}
                  {!admin && user.agent_allowed && confirming !== 'agent' ? (
                    <p className="runtime-update-note" role="note">{agentWarning}</p>
                  ) : null}
                  {confirming === 'agent' ? (
                    <div className="host-user-confirm" role="alertdialog" aria-label={`Allow Agent for ${user.name}`}>
                      <p className="runtime-update-note">{agentWarning}</p>
                      <div className="library-card-actions">
                        <button
                          type="button"
                          className="chip-button danger"
                          disabled={working != null}
                          onClick={() => void run(`agent:${user.id}`, () => updateDaemonUser(user.id, { agent_allowed: true }))}
                        >
                          {working === `agent:${user.id}` ? <LoaderCircle className="spin" size={13} /> : null}
                          Allow for {user.name}
                        </button>
                        <button type="button" className="chip-button subtle" onClick={() => setPending(null)}>Keep off</button>
                      </div>
                      <small>They still need an invite that includes Agent access for each device.</small>
                    </div>
                  ) : null}
                  {confirming === 'remove' ? (
                    <div className="host-user-confirm" role="alertdialog" aria-label={`Remove ${user.name}`}>
                      <p className="runtime-update-note">{removeUserWarning(user, props.hostName)}</p>
                      <div className="library-card-actions">
                        <button
                          type="button"
                          className="chip-button danger"
                          disabled={working != null}
                          onClick={() => void run(`remove:${user.id}`, () => deleteDaemonUser(user.id))}
                        >
                          {working === `remove:${user.id}` ? <LoaderCircle className="spin" size={13} /> : null}
                          Remove {user.name} and delete their data
                        </button>
                        <button type="button" className="chip-button subtle" onClick={() => setPending(null)}>Keep</button>
                      </div>
                    </div>
                  ) : null}
                  {confirming === 'revoke' ? (
                    <div className="host-user-confirm" role="alertdialog" aria-label={`Revoke ${user.name}’s devices`}>
                      <p className="runtime-update-note">
                        Sign {user.name} out of {deviceCountLabel(devices).toLowerCase()}? Their data stays on this
                        host, and a new invite lets them back in.
                      </p>
                      <div className="library-card-actions">
                        <button
                          type="button"
                          className="chip-button danger"
                          disabled={working != null}
                          onClick={() => void revokeDevices(user)}
                        >
                          {working === `revoke:${user.id}` ? <LoaderCircle className="spin" size={13} /> : null}
                          Revoke all devices
                        </button>
                        <button type="button" className="chip-button subtle" onClick={() => setPending(null)}>Keep</button>
                      </div>
                    </div>
                  ) : null}
                </div>
                {!renaming && !confirming ? (
                  <div className="library-card-actions">
                    <button
                      type="button"
                      className="chip-button subtle"
                      disabled={working != null}
                      onClick={() => setPending({ kind: 'rename', id: user.id, name: user.name })}
                    >
                      Rename
                    </button>
                    {!admin && devices > 0 ? (
                      <button
                        type="button"
                        className="chip-button subtle"
                        disabled={working != null}
                        onClick={() => setPending({ kind: 'revoke', id: user.id })}
                      >
                        Revoke devices
                      </button>
                    ) : null}
                    {!admin ? (
                      <button
                        type="button"
                        className="chip-button subtle"
                        disabled={working != null}
                        onClick={() => setPending({ kind: 'remove', id: user.id })}
                      >
                        Remove
                      </button>
                    ) : null}
                  </div>
                ) : null}
              </article>
            )
          })}
        </div>
      ) : null}

      <form className="host-user-add" onSubmit={add}>
        <input
          maxLength={80}
          value={name}
          aria-label="Name of the person to add"
          placeholder="Name, e.g. Maya"
          onChange={(event) => setName(event.target.value)}
        />
        <button className="secondary-action" type="submit" disabled={working != null || !name.trim()}>
          {working === 'add' ? <LoaderCircle className="spin" size={14} /> : <UserPlus size={14} />}
          Add person
        </button>
      </form>
    </div>
  )
}
