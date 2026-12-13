# Remote daemon trust

`brazierd` speaks plaintext HTTP to loopback callers and HTTPS to other
devices. Its default is a loopback listener. Authentication prevents unauthorized calls, but it does not encrypt
bearer credentials, conversations, attachments, or model output in transit.

For remote access, keep Brazier on `127.0.0.1:7614` and put one of these in
front of it:

- an HTTPS reverse proxy with a certificate the client validates; or
- an encrypted private-network tunnel such as Tailscale/WireGuard, with access
  controls limiting which peers can reach the daemon.

If the proxy filters paths, forward the pairing preview and claim routes for
pairing. Desktop checks that the advertised origin reaches the same daemon by
sending an empty-code preview to the reserved all-zero pairing UUID before
issuing a real invite; it does not require public access to `/health`.
If desktop can verify the origin only through `/health`, it warns that the
preview route could not be verified. Check your proxy and daemon version before
sharing. Confirmation is still required.

A direct non-loopback listener serves HTTPS with a self-signed certificate
created once per data directory (`<data-dir>/tls/`). Its SHA-256 is printed in
the ready line as `tls_certificate_sha256`, and pairing invites created by the
desktop for its local daemon carry it as `certificateSha256`. Desktop and mobile
accept exactly that certificate for the invite's host and port, so LAN pairing
on `https://<lan-ip>:<port>` works without a proxy or a CA. A desktop that
pairs from such an invite keeps the certificate with the saved connection and
accepts it for that address only; changing the address drops it, and pairing
again replaces it. The listener accepts TLS 1.3 with the X25519MLKEM768 hybrid
key exchange only, so a client whose TLS stack lacks it cannot connect. A data
directory from before this requirement gets a new certificate on its next
start and every paired device is revoked and must pair again:

```sh
brazierd --service --host 0.0.0.0
```

Changing networks does not replace the pairing certificate, even if its IP
address no longer matches this LAN. If you have permanently moved the host,
use **Re-pair** on this computer in **Connections → Invite Devices** or
**Manage → Pairing** to replace it explicitly. This revokes paired devices and
cancels pending invitations. Create a fresh invitation for each device.

Desktop opens its own daemon to the network the first time you create an invite:
it restarts the daemon on `0.0.0.0` at the configured server port with API keys
required, even if the server settings say localhost only. It stays reachable while
any paired client is active or an invite is pending, and returns to loopback at the
next launch after the last client is revoked.

Loopback callers can still use plaintext HTTP on the same port. Plaintext from
other devices gets `426 Upgrade Required` unless `--allow-insecure-remote` is
set. That flag is an unsafe escape hatch: a bearer sent over ordinary HTTP can
be read and replayed by anyone able to observe the connection. Do not expose
that listener to the public internet.

## Sharing a data directory between local apps

On macOS, Electron and native share saved remote profiles under the local data
directory in `desktop-connections.json`. Both use the bundled daemon's
`desktop-connections` helper over private pipes. It locks profile updates and
stores credentials in the same Keychain service; the JSON file contains only
metadata and credential references. Certificate pins, host identity, and agent
execution preferences travel with the profile. Each app keeps its own active
connection selection. Edits in the other app do not redirect an already-open
conversation; select the saved host again to apply changes to that app's session.

The first launch imports that app's previous profiles without replacing shared
edits. Each source is imported once, so opening an older profile store cannot
bring back a connection that was later forgotten in the other app. Legacy files
and Keychain entries remain available for recovery. Open Connections again to
refresh native's displayed list after changes in Electron.

Only one current `brazierd` process may own a data directory at a time. Its
OS-backed `daemon.lock` is held for the process lifetime, including for
`--service`; the file itself can remain after exit, and must not be removed
while any daemon may be running. A competing daemon exits with status 73
before opening the database. Quit any pre-lock Brazier versions before first
using the two desktop apps together: old daemons do not participate in the lock.

With `--desktop`, brazierd also publishes `<data-dir>/desktop-ready.json`.
It contains an owner-only loopback address, per-launch credentials, boot ID and
management API version. These are distinct from configured network API keys.
Launchers verify the boot ID through `/health` before authenticating, so a
descriptor left by a crash cannot silently point at a different daemon. The
running daemon wins regardless of the bundled version as long as the
management API major matches. On an incompatible major, quit the app that
started the daemon, then reconnect to launch the bundled version. The
`--service` descriptor remains credential-free; a service without desktop
discovery must be used through a separately configured connection.

The launching app alone supervises (and may stop) its daemon. Quitting a
second, connected app does not stop it. If the launching app closes or
restarts the daemon, the other app can reconnect. Listener changes must be
made in the launching app rather than silently restarting an adopted daemon.

## Owner and paired clients

Both desktop apps can scan pairing QR codes with a webcam or accept a pasted invitation. Scanning opens the same invitation review before a credential is claimed. Camera access is requested when scanning starts, and capture stops when the scan finishes or is cancelled. The native Mac app's invitation form also lets you select Tailscale explicitly; the receiving device must be on the same tailnet.

Device names are optional when creating invitations. An unnamed invitation takes the receiving device's system name automatically on Electron, native macOS and mobile. A name supplied by the host is preserved. The creation API accepts an omitted or blank `client_name`; the claim API accepts the receiving system name as `client_name`. Older clients that omit it receive the fallback label “Brazier device”. Scope grants and user ownership still come from the invitation.

Service mode creates an owner-only bootstrap key at
`<data-dir>/service/api-key` when deployment tooling does not supply one. Owner
keys retain full access for compatibility. Remote clients should receive their
own paired credentials instead of a copy of that owner key.

The service key and ready descriptor are created with owner-only permissions on
Unix and a protected owner-only DACL on Windows. Desktop connection profiles
encrypt remote credentials through the operating-system credential store and
never return them to the renderer; the main process injects the active bearer
only for requests to the exact selected daemon origin. If a secure credential
store is locked or unavailable (including Electron's Linux `basic_text`
fallback), Brazier starts in Local recovery mode and refuses to consume a
one-time pairing code or persist a remote credential.

Each data directory also receives a stable daemon instance UUID. Set a human
label with `--daemon-name` or `BRAZIER_DAEMON_NAME`; authenticated
`/api/v1/daemon/info` responses include that identity plus platform and
architecture so clients can name the machine on which work will execute.

The unauthenticated `/health` probe returns only `status` and `database` to
non-loopback peers and to requests carrying `Forwarded`, `X-Forwarded-For` or
`X-Real-IP` (so a same-host reverse proxy does not count as local); the daemon
version, engine and boot id are reported to direct loopback callers and in
authenticated `/api/v1/daemon/info`.
The pairing compatibility probe exposes the stable instance UUID, not the
per-start boot ID, so desktop and mobile can verify an origin without exposing
restart times.

## Users

A host has users, and every paired device belongs to exactly one of them. One
person's phone and laptop are two devices of the same user and share that
user's data; another user's devices never see it.

Private to each user: conversations and their messages, attachments and other
uploaded or generated files, memories and the memory on/off setting, generation
history, Agent, Computer Use and voice sessions, Agent workspaces and their
custom prompts, and approvals. Another user's id answers exactly as an id that
does not exist (`404`, or `400 blob not found` for a file digest), whether it is
named in a URL, in a request body, in a chat turn's `x-brazier-conversation` or
`x-brazier-parent-message` header, or as a `brazier_blob` attachment. Files stay
content-addressed: two users who upload the same bytes each hold the file, and
it is deleted from disk when the last holder lets go of it.

Shared by the whole host: installed models and their settings, runtimes,
downloads and MCP servers. Changing them needs the `management` scope, as
before.

There are two roles:

- `admin`: the host's owner. There is exactly one, with the fixed id `admin`.
  The bootstrap owner key and every device paired before users existed are this
  user, and all data that existed before belongs to it, so a host used by one
  person behaves as it always did.
- `member`: anyone the admin adds.

Only the admin creates, renames and removes users, issues invites for another
user, and sees or revokes another user's devices. The admin has **no** route
that lists or reads another user's conversations, memories, files, generations
or sessions. This is an API boundary, not encryption: the data is stored
unencrypted in the host's data directory, and anyone with that operating-system
account can read it there.

Agent and Computer Use run as the host's operating-system account, so a user
who can use them can read and change that machine's files, including other
users' data. They are therefore off for members until the admin sets
`agent_allowed` on the user. Until then an invite asking for the `agent` scope
for that user is refused, and turning it off again removes the scope from the
user's devices on their next request. Wherever the scope is being granted to a
member, the response carries `warnings: [{ "code": "agent_host_access",
"message": "…" }]`; a client must show it before the invite is shared or
accepted.

| Route | Who | Purpose |
| --- | --- | --- |
| `GET /api/v1/auth/users` | admin + `management` | Users with `device_count`, plus `agent_access_warning` to show beside the Agent switch |
| `POST /api/v1/auth/users` | admin + `management` | `{ "name", "agent_allowed"?: false }` → `201` with the user |
| `PATCH /api/v1/auth/users/<id>` | admin + `management` | `{ "name"?, "agent_allowed"?, "remote_computer_use"? }`; `warnings` is set when Agent is on for a member |
| `DELETE /api/v1/auth/users/<id>` | admin + `management` | Revokes the user's devices and deletes their data. The admin cannot be removed |
| `GET /api/v1/daemon/info` | any device | Adds `user: { id, name, role, agent_allowed, remote_computer_use }`: who this device is on this host |
| `GET`/`PUT /api/v1/memories/settings` | `inference` | The caller's own memory settings. `PUT { "enabled": bool }` changes the switch alone; a field left out keeps its value |
| `GET /api/v1/queue` | `inference` | The caller's place in the GPU queue (below) |

A user is `{ "id", "name", "role": "admin" | "member", "agent_allowed", "remote_computer_use" }`.

Computer Use on the host from a paired device also needs `remote_computer_use` on
the device's user. It is off for every user, the owner included, until the owner
turns it on; until then `/api/v1/computer/*` answers `403` with code
`remote_computer_use_off`. The host's own app is not affected.
`GET`/`PUT /api/v1/preferences/memory` remains for management clients and reads
and writes the caller's own setting too.

A chat turn that asks for memory (`brazier_memory`) gets `save_memory` and
`recall_memory` on the calling user's memories only, and only while that user's
own setting has memory on. The host takes the user from the device that sent
the request, never from the request body, and another user's conversation id
is dropped from a saved memory's source.

### Taking turns on the GPU

Chat, Responses and image/video generation requests from different users run
one user at a time, in the order users arrived; one user's own requests are not
held behind each other by this queue. A request that has to wait does not go
silent:

- a streaming chat or Responses request opens at once and first sends a load
  event with phase `queued` and the message "Waiting for another user's request
  to finish on this host…";
- `GET /api/v1/queue` returns `{ "running", "queued", "busy_with_other_user",
  "waiting_for_other_user", "users_ahead" }` for the caller. `running` and
  `queued` count the caller's own requests;
- `GET /api/v1/generate/active` describes only the caller's own job and adds
  `busy_with_other_user` and `waiting_for_other_user`.

Loading a model (`POST /api/v1/models/prepare`) takes a turn too, so one user
choosing a model cannot cut off another user's reply; its stream sends the same
`queued` phase while it waits. `POST /api/v1/generate/cancel` stops the caller's
running generation and takes their waiting ones out of the line.

None of these say who the other user is or what they asked for. Voice sessions
are not queued.

## Devices and scopes

Each paired client has a stable ID and name, the `user_id` it belongs to, plus
explicit scopes:

- `inference`: OpenAI-compatible inference, and the user's own conversations,
  attachments, memories, generation and voice; capabilities and the tool
  catalogue;
- `management`: model/runtime/download/preferences/MCP configuration, support,
  and administration of the user's own devices and invites (every user's, for
  the admin);
- `agent`: Agent and Computer Use session and approval APIs, for the user's own
  sessions. For a member it also needs `agent_allowed` on the user.

Scopes stay per device: a user's phone can hold `inference` alone while their
laptop also holds `management`.

The daemon stores only SHA-256 digests of high-entropy client credentials. A
credential is returned once when pairing is claimed. Removing a device in
Connections revokes its credential and closes its open connections without
restarting the daemon. Turning off pairing cancels outstanding invitations
without disconnecting paired devices. Turning off the OpenAI server closes its
connections; paired devices can still use the pairing listener.

## Connect a desktop

1. On a desktop connected to the host with management access, open **Manage → Connections**. Enter the daemon's reachable HTTPS origin and choose the device name and scopes. Create an invite to show a five-minute QR code and **Copy invite** fallback. Share either only with the intended device.
2. On the receiving desktop, open **Manage → Connections** and paste the invite into the pairing ID field. Legacy copied text is also accepted; supply the reachable origin if the old text omits it. Choose **Review invite** to check the host, origin, and granted scopes before you send the claim.
3. Choose **Confirm and save**, then **Connect now**. The model library groups files on the active host separately from models served by each configured inference server. Changing the active connection in the library switches the entire desktop.

### Where work runs

The pill beside the model picker shows which machine serves the model: **This computer** or the named remote. Open it to switch between saved connections, see whether each remote is reachable, reconnect, or open **Manage → Connections**. Switching is checked first, so an unreachable remote leaves the current connection in place.

In Agent mode on a remote, a second pill chooses where the agent's tools, files and commands run:

- **The remote** (default): sessions and tools run on the host, which needs the `agent` scope.
- **This computer**: sessions and tools run on this desktop's own daemon and only model requests go to the remote, which needs only the `inference` scope. The local daemon starts on demand. The choice is saved per connection.

Agent sessions stay on the machine that ran them, so each choice has its own session list.

### People on a host

On the host's own desktop (or any device paired as its owner with management access), **Manage → Connections** has a **People** group: add a person, rename them, sign all their devices out, or remove them. Removing a person deletes their chats, memories, files, generations and agent sessions on that host and asks first. There is no screen that shows another person's chats or memories.

- **Invites** go to a chosen person (**Who is this device for**, yourself by default). The choice appears once the host has a second person.
- **Agent** is off for a new person. Turning it on shows the host's warning first, and an invite for that person can include Agent only afterwards.
- **Remote computer use** is off for everyone. The owner turns it on per person to let that person's devices control the host's screen and browser.
- A receiving desktop shows **Joining <host> as <person>** and any warning in the invite review, before the claim is sent.
- The pill beside the model picker shows the person's name next to a remote host; its menu says whose data the device sees.
- While a request waits for another person's job on the host, a bar above the composer says so. It never says who the other person is.
- A person who is not the owner sees and revokes only their own devices; a device without management access is told why it cannot list them.

A host with one person shows a single line and an **Add person** field in that group; nothing else changes.

### Manage saved remotes

**Manage → Connections** shows each remote's state: connected, unreachable, access revoked, access denied, or a different daemon at the saved address. Renaming a remote never contacts it, so it works while the host is offline. A revoked credential (`401`) is repaired by pasting a new invite into the same connection (**Pair again**); deleting the active remote returns the desktop to this computer.

## Pairing API

An authenticated management client starts a short-lived pairing request:

```http
POST /api/v1/auth/pairings
Authorization: Bearer <owner-or-management-key>
Content-Type: application/json

{
  "client_name": "Dylan's laptop",
  "scopes": ["inference", "agent"],
  "ttl_seconds": 300,
  "user_id": "<user-id>"
}
```

`user_id` names the user the new device will belong to. It defaults to the
caller's own user, which for the owner is the admin; only the admin may name
another user. The response adds `user` and `warnings` beside `pairing` and
`code`.

The response shows the pairing code once. Transfer it through the intended
client's pairing UI or another authenticated channel. The client can check the
daemon identity, scopes, and expiry without consuming the code by sending
`POST /api/v1/auth/pairings/<pairing-id>/preview` with the same code body as the
claim. Include the preview's `daemon.instance_id` as
`expected_daemon_instance_id` in the claim to reject a changed host. The preview also
returns `user` and `warnings`, so the receiving device can show "Joining
<daemon.display_name> as <user.name>" and any Agent warning before it confirms.
The client claims it at:

```http
POST /api/v1/auth/pairings/<pairing-id>/claim
Content-Type: application/json

{ "code": "<one-time-code>" }
```

The claim route is code-authorized rather than bearer-authenticated. Codes
expire, are single-use, and stop accepting claims after eight incorrect
attempts. The successful response contains `api_key` once; store it in the
client's credential store. A paired management client can create another
pairing only with a subset of its own scopes; only an owner credential can
delegate arbitrary scopes. The claim response repeats `user` and `warnings`.

Management clients can inspect or cancel pairing requests and inspect or revoke
clients with:

- `GET /api/v1/auth/pairings`
- `DELETE /api/v1/auth/pairings/<pairing-id>`
- `GET /api/v1/auth/clients`
- `DELETE /api/v1/auth/clients/<client-id>`

A member with `management` sees and can cancel or revoke only their own
invites and devices; another user's id answers `404`. The admin sees all of
them, each with its `user_id`.

Invalid or revoked credentials receive `401 Unauthorized`. A valid client that
lacks the required scope receives `403 Forbidden`.

Voice stream tickets are bound to the user whose device created the session;
another user's device cannot list that ticket or terminate the session, while
the same user's other devices can. Revoking the device that started it also
invalidates its voice ticket and stops its live stream.
Agent and Computer approval decisions include the expected daemon execution
location, and the daemon rejects a stale or mismatched location before changing
the approval or grant ledger.
