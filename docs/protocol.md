# How codeenv talks to terminals

Shells run in a separate process, `codeenv ptyd`, which stays alive when the
web server restarts. codeenv starts it automatically and communicates through
the Unix socket `data_dir/ptyd.sock`.

This document covers internal communication. To connect a browser or write a
web client, see the [HTTP and WebSocket reference](api.md#terminals) and the
[WebSocket of a page](api.md#the-websocket).
The implementation is in `src/ptyd.rs`, `src/pty.rs`, and `src/terminal.rs`.

## Message format

Each message starts with a four-byte length, followed by a one-byte type and
the payload:

```text
length (u32 big-endian) | type (u8) | payload
```

The length includes the type and payload, but excludes the four length bytes.
The reader accepts lengths from 1 byte to 16 MiB. Type `1` is JSON; type `2`
is terminal bytes.

A connection normally carries one request and its response. `attach` keeps
it open for keyboard input and terminal output. A connection ending during
a message is an error, not an empty message.

## Who can connect

The socket is private, with permissions `0600`. The daemon also checks that
the client's Unix user matches its own.

Any process under that account can control terminals. codeenv checks ownership
by email in the web API; the daemon does not verify Cloudflare Access identity.

## Requests

JSON requests have an `op` field:

| `op` | Other fields | Action |
|---|---|---|
| `hello` | — | Read protocol and binary versions |
| `list` | — | List all terminals |
| `create` | See example below | Create a terminal |
| `kill` | `id` | Request terminal shutdown |
| `rename` | `id`, `title` | Change its title |
| `upgrade` | `exe`, `scrollback` | Replace the daemon with the binary at `exe`, keeping every terminal |
| `share` | `id`, `shared` | Make it visible to every user, or private |
| `input` | `id`, `data` | Type text into it without attaching (no resize) |
| `screen` | `id` | The text on its screen, in `screen`, one entry per row |
| `attach` | `id`, `cols`, `rows` | Receive its state, then new output |
| `resize` | `cols`, `rows` | Resize over an attached connection |
| `pipe_send` | `id`, `message` | Send a JSON message to a pipe session's program |
| `pipe_attach` | `id`, `from` | Receive a pipe session's log from byte `from`, then new records |

Example creation request:

```json
{
  "op": "create",
  "owner": "dev@example.com",
  "title": "Project",
  "cwd": "/home/dev/project",
  "shell": "/bin/bash",
  "env": [["TERM", "xterm-256color"]],
  "command": "pwd",
  "shared": false,
  "cols": 120,
  "rows": 32
}
```

`command`, `shared`, and `agent` are optional. `agent` marks a coding agent,
which gets the conversation view. With a `command`, the shell runs it
(`shell -l -i -c command`) and the terminal ends with it; without one, the
terminal is an interactive shell. `{id}` in a value of `env` becomes the
terminal's id. The shell receives the variables in `env`, `CODEENV_TERMINAL` (the terminal's id), and a selected set from the
daemon, including `HOME`, `PATH`, and locale settings. The most recent attachment or resize request sets the size shared by all clients of
that terminal.

## Responses

A successful response contains `"ok":true` and any relevant data:

```json
{"ok":true,"protocol":2,"version":"0.2.0","instance":"9f3a1c5e0b72"}
```

`instance` is random and changes each time the daemon process starts or
replaces itself.

`create` returns `id`; `list` returns `terminals`. An error contains
`"ok":false` and an `error` field.

## Attach to an existing terminal

After `attach`, the daemon:

1. Responds with `{"ok":true}`.
2. Sends terminal state in binary frames of at most 256 KiB: scrollback,
   screen, cursor, and modes tracked by the vt100 emulator.
3. Forwards new output in binary frames. Meanwhile, the client can send
   typed text, keys, and `resize` requests.
4. Sends `{"ok":true,"event":"exit"}` when the program exits.

The client resets its display terminal before replaying the received state.
A client that reads too slowly is disconnected. Reconnecting retrieves the
current state. Disconnecting a client does not stop the shell.

In the bridge of a terminal channel, each read must stay alive until the whole message
arrives. Cancelling a partial read when a key arrives would lose the position
in the stream.

## Pipe sessions

`create` with `"acp": true` starts the command with pipes instead of a
terminal, for an agent that speaks JSON messages, one per line (the Agent
Client Protocol). `cols` and `rows` are ignored, and a command is required. The
session appears in `list` with `acp` set, and `kill`, `rename` and `share` work
on it. `input`, `screen`, `attach` and `resize` do not apply.

The daemon relays and remembers. Each line the program prints, and each message
sent with `pipe_send`, is appended to `<socket>.pipes/<id>.log` as one JSON
record per line:

| Record | Meaning |
|---|---|
| `{"d":"in","m":…}` | A line the program printed |
| `{"d":"out","m":…}` | A message sent to it |
| `{"d":"junk","text":"…"}` | A line that is not JSON |
| `{"d":"exit","code":N,"stderr":"…"}` | The program ended, with the end of its error output |

A session whose program ended on its own stays in `list` (its `command` is
`ended`) with its log, until `kill` removes it. `pipe_attach` on it sends the
log and closes; `pipe_send` fails. `kill` on a running session removes it once
the program is gone. An upgrade does not carry ended sessions over.

A message is logged before it is written, so the log shows a request before its
answer. `pipe_attach` responds with `{"ok":true,"len":N}`, where `N` is the length
of the log, then sends the log from byte `from` in binary frames, followed by
new records as they are written. Frames can cut a record anywhere: the client
joins them and counts bytes, and attaches again from the last complete record
(or retains any partial record across reconnects). A client that attaches from
0 gets the whole history, which is how the web server rebuilds a conversation
after it restarts. The client has caught up with the log once it has received
`len` bytes: what it reads after that is live. A client that reads too slowly
is disconnected. After the `exit` record the stream ends. The session and its
files remain until it is closed, unless it was already asked to stop.

The program runs in its own process group. `kill` sends SIGTERM to the group,
and SIGKILL after three seconds. The error output goes to `<id>.err`.

## Stop programs

`kill` sends SIGHUP to the shell and foreground process group. After three
seconds, the daemon attempts SIGKILL if the watcher thread has not yet reaped
the shell. This does not supervise every descendant: a detached program may
keep running.

When terminal reading ends and the shell has been reaped, the daemon removes
the session and notifies clients. Session state is held in memory and is lost
when the daemon stops or the machine reboots.

## Versions and updates

`PROTOCOL` is returned by `hello`. Incompatible changes to the message format
must increment this value.

When codeenv starts and finds a daemon whose protocol or version differs from
its own, it asks the daemon to replace itself with the new binary. Terminals
are kept. This works with any daemon whose protocol is at least
`MIN_UPGRADABLE_PROTOCOL` and not newer than the server's. A daemon that
cannot do it must be stopped, which closes its terminals (see the
[restart procedure](troubleshooting.md#restart-the-daemon)). A daemon newer
than the server is not downgraded.

`codeenv ptyd-upgrade --socket data_dir/ptyd.sock` does the same on demand,
even when both versions match.

### How a daemon replaces itself

1. It refuses new terminals and stops reading the existing ones. Reading
   happens under each screen's lock, so no byte is read without being
   processed first. Whatever the programs print afterwards waits in the
   kernel's PTY buffer.
2. It writes `ptyd.state` next to the socket (mode `0600`): for each terminal
   its id, owner, title, sharing, pid, size, PTY descriptor number, and the
   screen with its scrollback, in the same form `attach` sends. For each pipe
   session it saves the same attributes, the two pipe descriptor numbers, and
   the length of its log; the log stays in its file.
3. It lets the PTY and pipe descriptors cross `exec` and calls `execv` on the new
   binary with `--restore`. The pid stays the same, so the shells remain its
   children.
4. The new daemon marks the descriptors close-on-exec again, rebuilds each
   terminal, deletes the state file, and then creates the socket.

Connected browsers lose their attachment for a moment and reconnect, which
sends them the screen again. Both the normal and alternate screen are saved,
including the history behind a full-screen program. A partial escape sequence
in the parser is not serialized; an upgrade in the middle of one can temporarily
misrender output until the program redraws. Keys typed during the switch can be lost. If the
new binary cannot be started, the old daemon resumes and nothing is lost. If
the state file cannot be read, the new daemon starts without those terminals,
whose shells keep running but can no longer be reached.

The state file has its own version, which must change with its format.
