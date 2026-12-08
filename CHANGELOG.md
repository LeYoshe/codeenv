# Changes

What changed in each version, and what to do when upgrading. The documents in
`docs/` describe the current version only; anything that depends on a
particular version belongs here.

## 0.4.0 - 2026-12-08

### Upgrading

- A page now keeps one WebSocket, `GET /api/ws`, with numbered channels for
  terminals, conversations, folder changes, and the lists of sessions and
  ports. The routes `GET /api/terminals/{id}/ws`, `GET /api/terminals/{id}/chat`
  and `GET /api/fs/watch` are removed. A script that used them must open a
  channel on `/api/ws` instead: see [docs/api.md](docs/api.md#the-websocket).
  The page no longer polls the lists of sessions and ports; `GET /api/terminals`
  and `GET /api/ports` remain.
- The daemon protocol is now 6. A running daemon of protocol 2 to 5 (so the one
  of 0.3.0) replaces itself and keeps its terminals; the state file it passes on
  is version 2.
- Commands are configuration only. Personal commands are gone: the page no
  longer adds, edits or shows them, `PUT /api/buttons` and the `buttons` field
  of `/api/me` are removed, and the files in `data_dir/users` are no longer
  read (delete them, or move the commands they hold to `config.toml`).
- A command now has a `mode`: `terminal` (the default), `chat` or `acp`.
  `agent = true` still works and means `mode = "chat"`. 0.3.0 rejects `mode`:
  to go back to it, remove `mode` from the commands of `config.toml`.
- ACP sessions need an adapter on the machine that speaks ACP protocol 2;
  codeenv does not ship one, and does not follow protocol 1. Use Claude's
  adapter 0.115 or later and, for Codex, `@agentclientprotocol/codex-acp`. For
  Claude Code, install
  [`@agentclientprotocol/claude-agent-acp`](https://github.com/agentclientprotocol/claude-agent-acp)
  and pin its version. See [docs/acp.md](docs/acp.md).

### Added

- One WebSocket per page for everything live: the page used to open a
  WebSocket for each terminal, conversation and the file watcher, and to ask
  the server for the lists of sessions and ports every few seconds. The server
  now pushes the lists when they change. See
  [docs/api.md](docs/api.md#the-websocket).
- A command opens as a terminal, a terminal with the conversation view, or an
  ACP session, chosen by `mode` in `[[buttons]]`.
- ACP sessions (experimental): an agent that speaks the Agent Client Protocol
  runs as a conversation without a terminal. The daemon keeps the agent and a
  log of its messages, so the agent and its conversation survive restarts of
  codeenv and of the daemon. The page shows:
  - permission requests, with the plan or the diff the agent attaches;
  - the agent's questions, as cards to answer with a click or in words;
  - helper agents (sub-agents) under the call that started them, with their
    report as its result; those that work in the background are also listed
    under the conversation, with a Stop button, and not in the text
    while they work (their call comes back in the text, with their report,
    once they are done);
  - the work that goes on in the background: the commands, with
    their output, and the helpers, each with a Stop button when the agent
    allows it, and an exact Working state given by the agent;
  - the folder the agent was started in, discreetly at the top;
  - the model and the effort, as lists, when the agent offers them (Claude and
    Codex do);
  - an agent's errors with their reason, not just "Internal error";
  - the session's mode, the context used and the cost.
  A session whose agent stopped stays, with its conversation, until it is
  closed.
- An ACP agent that asks for a login before opening a session (Codex) gets it
  from the environment of its command (`CODEX_API_KEY`, `OPENAI_API_KEY`): see
  [docs/acp.md](docs/acp.md#logging-in-to-the-agent).
- `acp_model` and `acp_effort` on a command start its ACP sessions with a
  model and an effort, which the person can change afterwards.
- `acp_mode` on a command keeps its ACP sessions in a mode (for Claude,
  `bypassPermissions`): it is asked when the session starts and the selector
  is locked. The names of modes belong to each agent.
- Closing the tab of a session asks whether to minimize it (it keeps running
  and stays in the Sessions list) or to end it, for everyone. The Terminals
  panel is now called Sessions, and "New terminal" is "New session": a command
  can open more than a terminal.
- `anywhere = false` on a command keeps it in its own `cwd`: the server ignores
  any other folder, and it no longer appears in the menu of a folder. Commands
  can have a `description`.
- With nothing open, the main area shows the commands as cards (their
  description, never the command line). The first visit of a browser starts a
  guided tour of the page, with bubbles that point at the commands, files,
  sessions, ports and tabs; it can be skipped, and the **?** button of the top
  bar starts it again. "New" (the `+` and `Alt+Shift+T`) asks which command to
  start.
- The right-click menu of a folder lists the commands that can run there and
  no longer has "Open terminal here".
- The tab of a session shows the command that started it under its name.
- An ACP session that is starting, or that cannot start (a login is missing,
  for example), says so in the middle of the conversation instead of showing
  an empty page with a small line of text below.
- The text of conversations (the conversation view too) is larger by default,
  and **A−** / **A+** change its size. The browser keeps the choice.
- `tools/browser/acp.cjs` checks the ACP page with a stand-in agent, in Chrome
  or, with `BROWSER=webkit`, in Safari's engine.

### Fixed

- A terminal daemon that replaced itself could, rarely, leave at once without a
  word, because it took its lock a few milliseconds before the previous image
  let go of it, and the terminals were then gone. It now waits for the lock when
  it replaces another daemon, and says so if it never gets it.
- The tab strip no longer shows a vertical scrollbar on systems that always
  display scrollbars.
- Renaming a session no longer ends by itself a few seconds later, and the
  lists of sessions and ports are drawn again only when they changed, so a
  click that began just before a refresh is not lost and a button armed to
  confirm stays armed.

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
