# codeenv

Terminals, files, and development web apps in your browser. codeenv runs on a
VPS behind a Cloudflare Tunnel protected by Cloudflare Access. The Rust binary
includes the web interface.

[Website and demo](https://leyoshe.github.io/codeenv/) ·
[Documentation](docs/README.md) · [Changes](CHANGELOG.md) · [Contributing](CONTRIBUTING.md)

[![Animated codeenv demo: terminal commands, editing and saving a file, and project search](site/media/demo.gif)](https://leyoshe.github.io/codeenv/#tour)

## Features

- **Persistent terminals**: shells keep running after a disconnect or a
  codeenv restart. Reconnecting restores the screen and scrollback.
- **Files**: browse, create, move, and delete files. The CodeMirror editor has
  syntax highlighting, preserves line endings and permissions, and warns
  when a file has changed on disk.
- **Search**: search file contents, regular expressions, and file names,
  respecting `.gitignore` and `.ignore`.
- **Transfers**: drag and drop files and folders to upload them, download
  folders as ZIP archives, and preview images and PDFs.
- **Commands**: buttons that run a command in a new terminal. A session ends
  with its command: quitting the program closes the terminal. Commands are set
  in the configuration, and users can run only those; admins can also open a
  plain shell. `{name}` in a command becomes the name given at launch, for
  example `claude --name {name}`.
- **Port forwarding**: access local servers through separate subdomains,
  including WebSockets. Terminal links to `localhost` use forwarding when
  configured.
- **ACP sessions** (experimental): an agent that speaks the Agent Client Protocol
  version 2 (the Claude and Codex adapters) runs as a conversation without a
  terminal, kept by the daemon across restarts. It shows permissions,
  questions, sub-agents and background commands (each can be stopped), and
  lists for the model and the effort. See [docs/acp.md](docs/acp.md).
- **Mobile**: a collapsible sidebar and extra terminal keys.

Terminals are shared: every user sees them by name and can attach to, rename,
or end them. Users listed in `admins` can also keep a terminal private, open a
shell and run commands marked `admin = true`. Closing
a tab offers to minimize or end the session; minimizing leaves it running. All users share the service's Unix account.

## Installation

Download an archive from [GitHub Releases](https://github.com/leyoshe/codeenv/releases)
and extract it. The archives include the binary, configuration examples, docs,
and dependency licenses. Builds are provided for Linux AMD64, Linux ARM64,
and macOS ARM64. Linux binaries require glibc 2.35+; macOS binaries target
macOS 14+ and are not notarized. To build from source instead:

```sh
cargo build --release
```

Follow the [deployment guide](docs/deployment.md) to install the binary and
configure systemd, the tunnel, Access, and domain names. Settings are described
in [config.example.toml](config.example.toml).

Keep `KillMode=process` in the service so terminals survive server restarts.
The separate `codeenv ptyd` daemon manages them and writes to
`data_dir/ptyd.log`. When you install a new version, codeenv replaces the
daemon in place and keeps the terminals.

## Usage

Click a file to open it; double-click to focus the editor. Double-click a
folder to open a terminal. Drag a file from the explorer into a terminal to
insert its path.

Closing the tab of a session asks what you want: **Minimize** hides the tab
and the session keeps running (as it does when you close the browser tab);
reopen it from the Sessions panel. **End session** stops it, for everyone who
has access to it. With nothing open, the main area shows the commands as
cards; the **+** at the end of the tabs asks which command to start. The first
visit of a browser starts a guided tour of the page, with bubbles that point
at the commands, files, sessions, ports and tabs; it can be skipped, and the
**?** button at the top of the sidebar starts it again.

Drag a tab to move it; on a touch screen, hold it first. The **⋯** of the
active tab, or a right click, opens its menu; sessions and search results have
the same button. When the tabs do not fit, scroll the strip with the mouse
wheel, the trackpad or a finger.

| Shortcut | Action |
|---|---|
| `Alt+Shift+T` | New session: pick a command |
| `Alt+Shift+P` or `⌘K` on Mac | Command palette and file search |
| `Alt+Shift+W` | Close the tab (asks whether to minimize or end a session) |
| `Alt+Shift+←/→` or `Alt+Shift+1…9` | Switch tabs |
| `Alt+Shift+F` | Search file contents |
| `Alt+Shift+E` | Focus the explorer |
| `Alt+Shift+B` | Toggle the sidebar |
| `Ctrl+S` or `⌘S` | Save in the editor |
| `F2` / `Delete` | Rename / delete in the explorer |

`Alt+Shift` shortcuts work outside terminal and editor views. In a terminal,
keys go to the running program, except `⌘K` and shortcuts reserved by the
browser. The keyboard button enables fullscreen and keyboard lock in browsers
that support them.

Terminal selections are copied automatically when the browser grants clipboard
access, and right-clicking a terminal pastes. When a program captures the mouse,
use `Shift+drag` (`⌥+drag` on Mac) to select text.

## Development

```sh
cat > dev.toml <<'CONFIG'
listen = "127.0.0.1:7690"
root = "."
[auth]
mode = "insecure"
user = "dev@example.com"
CONFIG
cargo run -- -c dev.toml
```

Open `http://127.0.0.1:7690`. Debug builds read `web/` from disk, so reloading
the page picks up frontend changes. Release builds require recompilation.

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
node --check web/app.js
```

The frontend uses JavaScript without a build step. Only the CodeMirror bundle
is built separately: run `npm ci && npm run build` in `tools/codemirror/`.

## Layout

| Files | Purpose |
|---|---|
| `src/main.rs`, `config.rs` | Startup and configuration |
| `src/auth.rs`, `api.rs`, `assets.rs` | Authentication, API, and web assets |
| `src/ptyd.rs`, `pty.rs`, `terminal.rs` | Terminal daemon, client, and terminal bridge |
| `src/mux.rs`, `watch.rs` | The page's one WebSocket (channels), and folder changes |
| `src/files.rs`, `transfer.rs`, `search.rs` | Files, transfers, and search |
| `src/proxy.rs`, `ports.rs`, `procinfo.rs` | Port forwarding and process information |
| `src/acp/` | ACP sessions: the state followed from the daemon's log, the page's view of it |
| `web/` | Interface; third-party libraries are in `web/vendor/` |

See the [API reference](docs/api.md), [ptyd protocol](docs/protocol.md), and
[troubleshooting guide](docs/troubleshooting.md).

## Security

Admins can open a shell; other users can run configured commands and interact
with shared terminals. All programs run under the service's Unix account.
Command selection and terminal ownership do not provide system isolation.
Use a dedicated account without passwordless sudo.

In production, use Cloudflare Access and set `hosts`. The `insecure` mode is
for local development only and requires a loopback listening address. Do not
expose it through a tunnel.

Each forwarded app gets its own subdomain. The proxy removes the Access token
and cookie, and restricts response cookies to the app's hostname. The API
rejects detected cross-origin requests.

The explorer checks that resolved paths stay within `root`. This restriction
does not apply to shell commands and does not replace Unix permissions. SVG
previews use a CSP `sandbox` policy.

## Contributing and license

See [CONTRIBUTING.md](CONTRIBUTING.md) for local development, issue reports,
and pull requests, and the [code of conduct](CODE_OF_CONDUCT.md) for how we
work together. Report vulnerabilities through the private channel in
[SECURITY.md](SECURITY.md).

codeenv is [MIT licensed](LICENSE). Bundled dependencies retain their own
[licenses and notices](THIRD_PARTY_NOTICES.md). Maintainers can find GitHub
setup, Pages deployment, and release steps in [the release guide](docs/releasing.md).
