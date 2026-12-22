# HTTP API

The web interface uses this API to manage terminals and files. Scripts can
use it too. The API follows the interface's needs and may change with codeenv.

## Send a request

In production, every request must carry a valid Cloudflare Access token.
Local development in `insecure` mode uses the configured identity. Requested
hostnames must be accepted by `hosts` or match a forwarded port.

To modify data or open a WebSocket, also send an `Origin` header whose hostname
and port match the request. Reads marked with `Sec-Fetch-Site: cross-site` or
`same-site` are rejected.

This example assumes a local instance in `insecure` mode on port 7690:

```sh
curl http://127.0.0.1:7690/api/me
curl -X POST http://127.0.0.1:7690/api/terminals \
  -H 'Origin: http://127.0.0.1:7690' \
  -H 'Content-Type: application/json' \
  -d '{"title":"Project","cwd":"."}'
```

Request bodies are JSON except for file uploads, which use raw bytes.
Application errors use `{"error":"message"}`. Authentication failures, body
parsing errors, and some routing errors may return text: check the status
and content type before decoding a response.

## Identity: `GET /api/me`

Returns the user, interface settings, and configured commands:

```json
{
  "email": "dev@example.com",
  "name": "vps1",
  "root": "/home/dev",
  "home": "/home/dev",
  "shell": "/bin/bash",
  "global_buttons": [],
  "admin": true,
  "port_host_template": "p{port}-vps1.example.com"
}
```

`name` is the machine's display name: `name` in the configuration, or the
hostname. The interface shows it in the header.
`admin` tells whether the user is an admin: they may open a shell, run admin
commands, and keep a terminal private. `global_buttons` lists the commands of
the configuration that the user may run.
`port_host_template` is `null` when port forwarding is disabled.

## Files

The `path` and `dir` parameters accept absolute paths or paths relative to
`root`. An empty path means the root. The explorer rejects paths that leave
this root after resolving symlinks.

| Request | Parameters or body | Result |
|---|---|---|
| `GET /api/fs` | `?path=...` | Directory: `path`, `entries`, `truncated` |
| `GET /api/fs/file` | `?path=...` | File: `path`, `content`, `version`, `readonly` |
| `PUT /api/fs/file` | `{"path":"...","content":"...","version":"..."}` | New `version` |
| `POST /api/fs/create` | `{"path":"...","dir":false}` | Created path; `dir:true` creates a directory |
| `POST /api/fs/mkdirs` | `{"dir":"...","path":"a/b/c"}` | Creates missing directories and returns `path` |
| `POST /api/fs/rename` | `{"from":"...","to":"..."}` | New `path` |
| `POST /api/fs/delete` | `{"path":"..."}` | `{}`; deletes directories recursively |

Each directory entry has `name`, `dir`, `link`, `size` in bytes, and `mtime`
in seconds since January 1, 1970. `truncated:true` means the listing reached
its limit of 5,000 entries.

The editor reads and writes UTF-8 text up to 5 MiB. To save, send back the
`version` received when reading. If the content on disk has changed, the
server returns `409`. Omitting `version` requests replacement without that
check. Saving writes a temporary file, then renames it. Editor saves within
one codeenv process serialize this check and replacement. External writers
and uploads do not take the editor lock.

Renaming rejects an existing destination. Renaming or deleting a symlink acts
on the link, not its target. These operations do not lock out concurrent
filesystem access by other programs.

## Uploads and downloads

### Upload: `PUT /api/fs/upload`

Send a raw chunk in the body with these URL parameters:

| Parameter | Meaning |
|---|---|
| `dir` | Destination directory |
| `path` | Relative path, such as `project/src/main.rs` |
| `id` | 1–40 ASCII letters, digits, or hyphens; use the same ID for every chunk |
| `offset` | Bytes already received; `0` to start |
| `done` | `true` for the last chunk |
| `overwrite` | `true` to allow replacing an existing file |

The response contains `size`, the number of bytes received, and `path`, which
is `null` until completion. Chunks are written to a hidden temporary file,
published when the upload finishes. Without `overwrite`, publication uses a
hard link to avoid replacing a file created by another upload; the destination
filesystem must support hard links. With `overwrite`, it uses a rename.
Missing subdirectories are created.

The server accepts at most 64 MiB per request; the interface sends 32 MiB.
An oversized chunk receives `413` and its bytes are rolled back. An incorrect
`offset` receives `409`. A body-stream error rolls the chunk back to its starting
offset, allowing a retry. If rollback itself fails, or the server crashes, cancel
the upload before starting over with a new ID. Send chunks sequentially for
each upload ID.

`DELETE /api/fs/upload?dir=...&path=...&id=...` removes the temporary file.

### Download and preview

- `GET /api/fs/download?path=...` downloads a file or builds a ZIP for a
  directory. The ZIP skips symlinks, special files, and codeenv temporary
  files. It may include a report of skipped entries.
- `GET /api/fs/raw?path=...` displays an image or PDF. Other types receive
  `415`. SVGs receive a CSP policy that blocks scripts and prevents access
  to the interface's origin.

## Search

`GET /api/search/text?dir=...&q=...&regex=false&case=false` searches file
contents. `regex` enables regular expressions; `case` makes the search
case-sensitive.

Results stream as one JSON object per line (NDJSON). Example:

```json
{"file":"/home/dev/a.txt","matches":[{"line":3,"text":"hello","ranges":[[0,5]]}],"more":false}
{"done":true,"files":1,"matches":1,"truncated":false,"ms":12}
```

`line` starts at 1. `ranges` holds highlight positions within `text`, in UTF-16
units like JavaScript string indices. Long lines are shortened around the
first match. `more` means the file has additional matches; `truncated` signals
an overall result or time limit.

Search excludes `.git`, binary files, and files larger than 2 MiB. It normally
respects `.gitignore` and `.ignore`; see
[troubleshooting](troubleshooting.md#search-returns-unexpected-results) for
exceptions. Up to four content searches can run at once; further requests
receive `429`.

`GET /api/search/files?dir=...&q=...` searches file names and returns up to
50 results: `[{"path":"...","rel":"...","marks":[0,2]}]`.
`rel` is the path relative to the searched directory; `marks` gives UTF-16
positions to highlight.

## Terminals

| Request | Body or parameters | Result |
|---|---|---|
| `GET /api/terminals` | — | The user's terminals and every shared terminal |
| `POST /api/terminals` | `{"title":"...","cwd":"...","button":"id","shared":false,"resume":{"session":"...","fork":false}}`; all fields optional | Created terminal |
| `GET /api/acp/sessions` | `command=<id of an ACP command>`, `cwd=<folder>` | `{"sessions":[{"id","title","updated_at","held","held_by"}],"error":null}`: the earlier conversations of the agent in that folder, the latest first |
| `PATCH /api/terminals/{id}` | `{"title":"...","shared":true}`; both fields optional | `{}` |
| `DELETE /api/terminals/{id}` | — | `{}`; requests terminal shutdown |

`resume` starts an ACP session from an earlier conversation, as listed by
`GET /api/acp/sessions`: `session` is the agent's own id, and with `fork` a copy
is made instead. A conversation that a session here already holds can only be
copied (`409` otherwise). It is refused for a command that does not speak ACP.

A terminal has `id`, `title`, `owner`, `created`, `cwd`, `command`, `clients`,
`activity`, `pid`, `shared`, `acp` (an [ACP session](acp.md):
there is no terminal, so the page opens a `chat` channel instead of a
`terminal` one), and
`acp_mode` (the initial mode configured for the session, empty if none), and
`button` (the name of the command that started it, empty for a shell).

The `cwd` of `POST /api/terminals` is ignored for a command with
`anywhere = false`: it runs in its own `cwd`.

A terminal is private to its owner unless `shared` is true. Any user can
attach to a shared terminal, type in it, rename it, or end it. Only the owner
can change `shared`; other users receive `403`. Making a terminal private
closes other users' open terminal and chat channels on the same web server.
Access is checked again when a channel opens, before its initial state is sent.
These notifications are local to that web server, not synchronized across
multiple web servers connected to the same daemon.

Only users listed in `admins` can keep a terminal private (see `admin` in
`/api/me`). For everyone else, terminals are always
created shared even if creation requests specify `"shared":false`. A later
request to make one private is refused with `403`. With no `admins`
configured, anyone can. A terminal that is not visible to the user receives
`404`. `created` and `activity` are Unix timestamps in seconds.
`command` is the foreground process name when the system can read it.

On creation, `cwd` can be absolute, relative to `root`, or start with `~/`.
An empty value means `root`. Unlike the explorer, the shell can access other
directories allowed by Unix permissions. `button` is the id of a command from
`/api/me`. The server runs that command, never text from the request: the
terminal ends when the command exits. Without `button`, an admin gets a shell
and anyone else receives `403`; an admin command refused to a user is `403`
too, and an unknown id is `404`. `max_terminals` limits how many terminals a user can own; reaching the limit
returns `429`.

See the [daemon protocol](protocol.md) for internal communication.

## Conversation view

These routes are for an [ACP session](acp.md). They follow the terminal's
visibility: a user who cannot see a terminal gets 404. The conversation itself is the `chat` channel of the
[WebSocket](#the-websocket).

| Route | Purpose |
|---|---|
| `GET /api/terminals/{id}/media/{media}` | A picture seen in the conversation |
| `POST /api/terminals/{id}/upload?name=…` | Stores an attached file of any type (up to 100 MiB) and returns `{"path":…}` |

## Commands and ports

`{name}` in a command is replaced by the terminal's title, quoted for the
shell.

Commands come only from the configuration; there is no route to add one.

`GET /api/ports` lists local ports allowed by the configuration. Each object
contains `port`, `process`, `pid`, `url`, `cmdline`, `cwd`, and `terminal`.
`url` is `null` when forwarding is not configured. `terminal` is `null` or
`{"id":"...","title":"..."}` when the originating terminal was found. On Linux
the terminal is identified by the `CODEENV_TERMINAL` variable that every
process started there inherits, so it is found even when a server detaches
from the shell. On macOS only the process tree is used, which loses a server
whose parent has exited.

## The WebSocket

A page keeps one WebSocket, `GET /api/ws`, for everything that changes while
it is open: terminals, conversations, folder changes, and the lists of
sessions and ports. It passes the same checks as the other routes: host,
authentication, and a same-origin `Origin` header. The person is the one of
the upgrade request. The REST routes above stay for scripts and for the first
load of a page.

The WebSocket carries numbered **channels**. The client chooses the number
(0 to 65535) when it opens a channel; the number is free again after the
channel closes. The browser does not reuse a number on the same connection,
so frames already in flight cannot reach a replacement channel.

### Frames

Text frames hold one JSON object.

| Direction | Frame | Meaning |
|---|---|---|
| client → server | `{"op":"open","ch":N,"kind":"…", …}` | Open channel `N`; the other fields depend on `kind` |
| client → server | `{"op":"close","ch":N}` | Close channel `N`. The server does not answer |
| client → server | `{"ch":N,"m":<json>}` | A message for channel `N` |
| server → client | `{"op":"opened","ch":N}` | The channel is open. Nothing else arrives on it before this |
| server → client | `{"op":"closed","ch":N,"reason":"…","message":"…"}` | The channel ended, or could not open |
| server → client | `{"ch":N,"m":<json>}` | A message from channel `N` |

`reason` is one of:

- `not_found`: the session does not exist or is not visible to the person.
  The channel also ends with this when the session stops being visible
  (sharing removed, session ended).
- `forbidden`: the session exists but does not have this view (a `chat`
  channel on a terminal, which has no conversation).
- `ended`: the view ended on its own. This can happen during a daemon
  upgrade while the program keeps running; only a terminal's `exit` message
  confirms that its process ended.
- `error`: anything else; `message` says what. Opening a number that is
  already open ends both channels with `error`. A connection has at most 64
  open channels; one more is refused with `error`.

A binary frame is the channel number in two bytes, big endian, then the
bytes for that channel. Only `terminal` channels use them, in both
directions.

A frame the server cannot read, a message for a channel that is not open, and
an unknown `op` are ignored: the connection stays. Closing the WebSocket ends
all its channels. Terminals and agents keep running.

Outgoing frames of all channels go through one queue of 64 frames. A channel
whose messages fill it waits, so a page that does not read slows its own
connection and does not make the server grow. Each channel also has a bounded
incoming queue; if it stops reading and fills that queue, it closes with
`error` so the other channels remain usable.

### Channels

| `kind` | `open` fields | What it carries |
|---|---|---|
| `terminal` | `id`, `cols`, `rows` (default 120 × 32) | A terminal |
| `chat` | `id` | The conversation of an ACP session |
| `fs` | — | Folder changes. One per connection |
| `sessions` | — | The list of sessions |
| `ports` | — | The list of listening ports |

**`terminal`**: binary frames carry the bytes of the terminal in both
directions, untouched; the first ones are the screen when the channel opens.
The client sends `{"ch":N,"m":{"type":"resize","cols":120,"rows":32}}` to
resize. The server sends `{"ch":N,"m":{"type":"exit"}}` when the program
exits, then `closed` with `ended`. Closing the channel leaves the terminal
running.

**`chat`**: the messages of the [ACP session](acp.md) (`{"t":…}`), in both
directions as its reference gives them. A terminal has no conversation: the
channel is refused with `forbidden`.

**`fs`**: the client sends the complete list of folders each time it changes:

```json
{"ch":3,"m":{"dirs":["/home/dev/project","/home/dev/project/src"]}}
```

The server answers `{"ch":3,"m":{"changed":"/home/dev/project"}}` when an
entry in one of those folders is created, changed, renamed, or removed,
including changes made by shells and other users. Pending changes for each
folder are merged and sent on a 150 ms timer, including while changes
continue to arrive. Subfolders are not watched unless listed. Folders
outside `root` are ignored. A channel watches at most 256 folders.

**`sessions`**: the server sends `{"ch":N,"m":{"terminals":[…]}}` when the
channel opens, then each time the list changes. The terminals are the objects
of `GET /api/terminals`. Creating, renaming, sharing and ending a session is
sent at once; what the programs do (activity, foreground command) is read
from the daemon every 2 seconds and sent if it differs.

**`ports`**: the server sends `{"ch":N,"m":{"ports":[…]}}` when the channel
opens, then each time the list differs from the last one sent, read every 5
seconds while the channel is open. The ports are the objects of
`GET /api/ports`. The page opens the channel while its ports panel is open.

Closing a `sessions` or `ports` channel ends the reading.
