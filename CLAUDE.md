# Working on codeenv

This file covers the basics of changing the project, by hand or with a coding
assistant. The [README](README.md) explains usage; [docs/](docs/) contains the
guides and references.

## Check a change

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
node --check web/app.js
node --check web/chat.js
node --check web/mux.js
```

Use the README's local `insecure` configuration to try the interface. Check
affected features in a browser: terminal reconnection, editing, search, or
transfers. Linux-specific code (`/proc` inspection, signals) also needs
validation on Linux.

Debug builds read `web/` from disk. Release builds embed it. The frontend has
no build step except for the CodeMirror bundle: run `npm ci && npm run build`
in `tools/codemirror/`.

## Keep these constraints in mind

- The `codeenv ptyd` daemon keeps terminals alive across web server restarts.
  Keep `KillMode=process` in the systemd service.
- An incompatible daemon message change requires incrementing `PROTOCOL`. The
  daemon replaces itself with the new binary and keeps its terminals, through
  `exec` with the PTY descriptors left open (`upgrade` in `src/ptyd.rs`).
  Changing the state file format also requires incrementing `STATE_VERSION`.
  Keep `MIN_UPGRADABLE_PROTOCOL` at the oldest protocol that can do this: an
  older daemon must be stopped, which closes its terminals. Cover a change
  with `tests/ptyd_upgrade.rs`, which runs the real binary.
- Requests pass through host checks, authentication, and optional port
  forwarding. API routes also check the origin.
- A page has one WebSocket (`/api/ws`, `src/mux.rs`). Authentication and the
  origin are checked when it opens; the access to each channel is checked when
  the channel opens and again when access changes, inside the code that serves
  it. A new kind of channel must do the same, and must end when the person
  loses access. The chat gateway is not a channel: it stays on its own
  listener.
- The chat gateway (`src/chat/gateway.rs`) has no authentication. It must stay
  on its own loopback listener, never on the router that the tunnel reaches.
  It passes credentials on untouched and must not log headers or bodies.
  Browsers receive only the common format of `src/chat/model.rs`; agent
  specifics stay in an adapter.
- An ACP session (`mode = "acp"`, `src/acp/`, `src/ptyd_pipe.rs`) runs as a
  pipe session of the daemon, which keeps a log of every message; codeenv only
  follows the log, so its state must stay a function of the log. Only
  protocol 2 is followed (`src/acp/state/v2.rs`); keep what is specific to an
  adapter (Claude's `SendMessage` relay, its usage metas) named as such. Keep the
  client's capabilities to forms for the agent's questions (no file access, no
  terminals for the agent) unless a feature needs more and checks paths like
  the explorer does. The
  command comes from the configuration, as for any session. An incompatible
  change of the log format or of the pipe requests needs a new `PROTOCOL`.
- A session runs a command from the configuration (`[[buttons]]`) or, for an
  admin, a plain shell. `POST /api/terminals` takes a command id, never command
  text, and `admin` commands stay hidden from other users. Keep that check on
  the server: the interface only hides what is refused.
- Each forwarded port uses a separate subdomain. An app served on the UI's
  origin could call its API.
- Keep asset paths in HTML in the form `"/assets/…"`: the server recognizes
  them and adds content hashes.
- Explorer operations use the path resolution functions in `src/files.rs`.
  Use `open_regular` to read files; it rejects FIFOs and devices. Shells keep
  the permissions of the service's Unix account.
- Files and terminal output may contain hostile content. Keep control
  character filtering for inserted paths and the CSP policy for SVG previews.

## Write plainly

Use short sentences and familiar words. Comments explain a constraint or a
decision; they should not repeat each instruction. Name variables by their
role: `request`, `terminal`, `listing`, `upload`. Keep common abbreviations
such as `pid`, `cwd`, and `ws`.

Write all project text in English: documentation, code comments, log messages,
interface labels, tooltips, accessibility text, and errors.

Remove unused parameters and repetition. Add an abstraction when it makes
existing code easier to follow. Preserve third-party files in `web/vendor/`.

Use `files::http_err` when an error needs a specific HTTP status. Document
actual behavior and its limits. Avoid absolute guarantees that the code
cannot support.
