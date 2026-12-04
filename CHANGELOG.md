# Changes

What changed in each version, and what to do when upgrading. The documents in
`docs/` describe the current version only; anything that depends on a
particular version belongs here.

## Unreleased

### Upgrading

- The daemon protocol is now 6. A running daemon of protocol 2 to 5 replaces
  itself and keeps its terminals; the state file it passes on is version 2.

### Added

- A command opens as a terminal, a terminal with the conversation view, or an
  ACP session, with `mode = "terminal" | "chat" | "acp"` in `[[buttons]]`.
  The command dialog has a selector for it. `agent = true` still works and
  means `mode = "chat"`.
- ACP sessions (experimental): an agent that speaks the Agent Client Protocol,
  such as the Claude adapter `@agentclientprotocol/claude-agent-acp`, runs as
  a conversation without a terminal. The agent is kept by the daemon with a
  log of its messages, so it and its conversation survive restarts of codeenv.
  The page shows permission requests (with the plan or the diff), the agent's
  questions, helper agents under the call that started them (and a way to
  write to those in the background), the session's
  mode, the context used, the cost and the plan's limits. A session whose
  agent stopped stays, with its conversation, until it is closed. Helpers that
  work in the background are listed under the conversation, with a box to write
  to them. The text of conversations is larger by default and its size can be
  changed. See
  [docs/acp.md](docs/acp.md).

## 0.3.0 - 2026-11-27

### Upgrading

- The daemon of v0.2.0 (protocol 1) cannot replace itself, so this version
  cannot keep its terminals. Stop it once, which closes its terminals, and
  restart the service: see
  [Restart the daemon](docs/troubleshooting.md#restart-the-daemon).
  From this version on, installing a newer binary keeps the terminals.
- The daemon protocol is now 5: it carries the `shared` field and the
  `upgrade`, `input` and `screen` requests, and a `command` is now run by the
  shell instead of typed into it.
- Only admins can open a plain shell or add commands. Everyone else runs the
  commands of the configuration. Add `admin = true` to a command to restrict it
  to admins. With no `admins` configured, everyone is an admin, as before. The
  personal commands of users who are not admins stay in their files but no
  longer appear. `POST /api/terminals` takes `button` (a command id) in place
  of `command`, and `/api/me` returns `admin` in place of `private_terminals`.

### Added

- A command marked `agent = true` is a coding agent. Only its terminal gets the
  conversation view and the gateway address; other terminals have neither.
  Terminals started before this version have no view.
- A session ends with its command: quitting the program (for example `exit` in
  an agent) closes the terminal and frees its name, instead of leaving a
  shell.
- Terminals can be shared. Shared terminals appear by name in every user's
  list, and anyone can attach to, rename, or end them. `admins` in the
  configuration lists the users who may keep a terminal private; with no
  `admins`, everyone may.
- A dialog on every new terminal asks for a name and whether to share it. It
  first offers to resume a terminal that is already running.
- `{name}` in a command becomes the name given at launch, for example
  `claude --name {name}`.
- The explorer updates by itself when files or folders change, through the new
  `GET /api/fs/watch` WebSocket.
- The daemon replaces itself with a newer binary without ending terminals.
  codeenv does it when it finds a daemon of another version, and
  `codeenv ptyd-upgrade` does it on demand.

- An experimental conversation view, off by default, which opens first when
  enabled (`[chat]` in the
  configuration): a chat drawn from the traffic between Claude Code and its
  model, with questions to choose from, pictures in both directions, and
  permission prompts. Agent terminals created while it is enabled have
  `ANTHROPIC_BASE_URL` set to a gateway on loopback; terminals that already
  run are not connected. `chat.keep` writes conversations to
  `data_dir/conversations`; by default they stay in memory. See
  [docs/chat.md](docs/chat.md). It shows sub-agents under their call, slash
  commands and compactions as events, every form of question Claude Code asks,
  and accepts files of any type (up to 100 MiB).

### Changed

- Dependencies are up to date. The terminal emulator (`vt100` 0.18) now
  moves rows into the scrollback when a terminal gets shorter, and pulls them
  back when it gets taller, as xterm does. Four advisories in `rustls-webpki`,
  `webpki-root-certs`, `url` and `tokio` no longer apply. A dependency audit
  runs in CI.
- The machine's name (`name` in the configuration, by default the hostname)
  is shown in the header as a coloured pill, with a colour taken from the
  name, so several machines are easy to tell apart. It also stays visible on
  narrow screens.
- Closing a terminal's tab only hides it. A terminal ends when someone ends it
  from the Terminals list.
- The Ports panel lists every listener, without a folded section. On Linux a
  server is matched to its terminal even when it detaches from the shell, using
  the new `CODEENV_TERMINAL` variable.
- `max_terminals` counts the terminals a user owns.
