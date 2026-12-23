# Isolated desktop for Computer Use

Status: proposal, with a Linux prototype behind a setting that is off by default.

Computer Use can control a browser or the user's own desktop. This adds a third
target: a desktop of the agent's own that nobody sees. An agent can open and test
graphical apps there while the user keeps their screen, mouse and keyboard.

## Recommendation

- Use KWin where it is installed, and say what is missing where it is not.
- Later, add a small wlroots compositor that Brazier can ship, for other desktops.
- Describe it as keeping the agent out of the way, never as a sandbox.
- Before turning it on for everyone, add a live view with takeover, and hide the
  user's credentials and Brazier's own data from apps in it.

## What the prototype does

The user turns on **Settings → Computer → Isolated desktop (experimental)** and
picks **Isolated Desktop** as the chat target. The first allowed action starts it:

| Part | Purpose |
| --- | --- |
| `bwrap` | A process namespace that everything runs in |
| `dbus-daemon` | A session bus of its own |
| `kwin_wayland --virtual` | The compositor, without a screen |
| `pipewire`, `wireplumber` | Needed by the portal's shared screen |
| KDE's portal backend | Screenshots, pointer and keyboard |

It has its own home and runtime directory, both temporary. The agent opens apps
with a new action, `launch_app`, which takes one command line. Every other action
is the same as on the user's desktop, and uses the same driver.

On the development machine it is ready in under a second and uses about 170 MB
of memory with nothing open, 120 MB of it KWin.

Brazier talks to KDE's portal backend rather than to the portal in front of it.
The portal looks up the process that calls it, and it cannot see Brazier's from
inside the namespace. The backend is not a public interface, so a KDE update
could change it.

## Which compositor

| Choice | For | Against |
| --- | --- | --- |
| KWin (prototype) | Already on KDE systems. The existing driver works. | Large to install elsewhere. Needs PipeWire and a portal. Too big to ship with Brazier. |
| A wlroots compositor, such as `cage` or `labwc` | Small enough to ship. Has direct protocols for screenshots and input, so no portal or PipeWire. | A second driver to write and test. Another program to ship and update. |
| GNOME's Mutter, headless | Already on GNOME systems. | Its portal asks for consent in a dialog that nobody could see. |
| Xvfb | Simple, and Brazier has an X11 driver. | X11 only, while apps are moving to Wayland. |

## Other Linux desktops

The isolated desktop does not use the host's compositor, so it should work on
GNOME or X11 when KWin, KDE's portal, PipeWire and Bubblewrap are installed.
**This was only tested on KDE Wayland.** When something is missing, Brazier names
it and starts nothing. A system that forbids unprivileged user namespaces cannot
run it either.

Apps that only support X11 do not work yet, because the prototype does not start
Xwayland. GPUI apps, Brazier's included, ignore scrolling from KDE's portal.

## Watching and taking over

In the prototype the user sees a screenshot in the chat after each action, and
the last one on the Computer page. They cannot click in it.

Next would be the live view that browser sessions have, fed by screenshots or by
the PipeWire stream that is already running. Clicks and keys in that view would
go to the isolated desktop, and the agent would wait while the user has control.

## Safety overlay and approvals

- The overlay and its emergency stop key exist because the agent shares the user's
  pointer and keyboard. Here it does not, so neither is used. **Stop Computer
  Use** in the chat ends the desktop. The key does not.
- Actions ask for approval as they do for the other targets.
- `launch_app` runs a command as the user. In chat it asks every time, even with
  "Allow for this session" or "Chat acts without asking". The full command is shown.
- Once a terminal is open, typing into it is as powerful as `launch_app` and
  follows the normal typing rule.
- Only the app on the same computer can start one. A paired phone cannot.

## Lifecycle and cleanup

The namespace's first process is a small shell script that reads commands from a
pipe that Brazier holds. It ends when the pipe closes, and the kernel then ends
everything else in the namespace, including programs that moved to the background.
So a crash of Brazier cleans up too. The script ends the other processes itself
before it deletes the temporary files, or KWin would write to them meanwhile.

The desktop ends when the user stops Computer Use, changes the target, turns the
setting off, deletes the session, or quits Brazier. Apps are killed rather than
asked to close, and their settings and logins are lost with the home directory.
There is no idle limit yet.

## What it does not protect

It is not a security boundary. Apps in it run as the user, and they can:

- read and change every file the user can, by its full path;
- use the network and the system bus;
- use the graphics card, memory and processor without a limit.

It does hide the user's session bus, Wayland display and sound, removes
environment variables that look like secrets, and gives apps a separate home.
That prevents accidents. It does not stop a program that means harm.

Brazier's agent sandbox already hides credentials and limits writes to the
workspace with Bubblewrap. Using the same rules here is the natural next step.

## The same idea elsewhere

These are notes from general knowledge, not tested designs. Neither is built.

**iOS simulators on a Mac.** A target per simulator. Xcode's `simctl` can start
one, install and open an app, and take screenshots. It cannot tap or type, so
input needs a helper built on Apple's UI testing framework, or Accessibility
control of the Simulator window, which would take over the user's pointer. It
needs a full Xcode and several gigabytes for each iOS version. Stopping is
`simctl shutdown`.

**A virtual machine for work tasks in chat.** This is the option that would be a
real boundary: its own files and accounts, and snapshots to undo a task.

| | Estimate |
| --- | --- |
| Disk image | 2–5 GB to download for Linux with a desktop, 10–20 GB in use |
| Memory | 2–4 GB while running, which a local model then cannot use |
| Linux | QEMU with KVM. The user needs access to `/dev/kvm`. |
| macOS | Apple's Virtualization framework. A separate ARM image. |
| Windows | Hyper-V, which Home editions lack, or QEMU |

Brazier would also have to build, sign, host and update the images, and give the
user a way to move files in and out. That is a project of its own.

## Open questions

1. Is KWin-only acceptable for a first release, or should it wait for a compositor
   that Brazier can ship?
2. Should coding agents get this target, or only chat?
3. Should the home directory be kept between tasks, so that logins last?
