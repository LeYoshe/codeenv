# Changes

What changed in each version, and what to do when upgrading. The documents in
`docs/` describe the current version only; anything that depends on a
particular version belongs here.

## Unreleased

### Fixed

- In the explorer, a click or a drag could get lost just after a rename or a
  move: when the server reported the change the tree already showed, the tree
  was drawn again and its rows replaced. A folder reported changed that lists
  the same entries no longer redraws the tree.

## 0.7.0 - 2027-01-01

### Fixed

- A turn of hundreds of steps, as an agent that works alone makes, no longer
  slows the browser down. A turn comes with its last 40 steps, and
  **Load earlier steps** fetches the ones before, 40 at a time. While the agent
  works, only the steps that changed are sent and drawn again, and the steps
  that leave the last 40 are no longer updated. A group of steps or a step you
  opened or closed stays that way while the agent writes.
- Reading the log of a long session when codeenv starts no longer takes
  minutes: a command's output and a helper's calls are found by index, not by
  going through the whole conversation. A session of 235,000 messages is read
  in 8 seconds instead of 5 minutes, during which its tab kept reloading. A
  new call is no longer looked for through the whole conversation first: a log
  of 364 MB with 195 helpers is applied in 0.6 seconds instead of 11. This
  also speeds up taking up a long earlier conversation, which the agent
  replays.
- A tab no longer shows a conversation while it is being read: after codeenv
  starts, or while the agent replays an earlier conversation a new session
  takes up. It says the conversation is loading, then shows it whole; before,
  it drew it piece by piece, scrolled on its own and hung.
- A helper's steps and a command's output are sent only while the page shows
  them (an open call, or the drawer). A session with many helpers no longer
  sends all their steps at each change.
- A helper whose agent reports its state as `unknown` (Codex does, for
  helpers it no longer follows) is no longer shown as working, as ACP asks.

### Changed

- **Reload open tabs after upgrading.** The `draft` message carries the steps
  that changed (`first`, `len`, `changes`, `reset`), `state` includes
  `draft_first`, a turn may carry `omitted`, and the page asks for earlier
  steps with `parts`. The page says what it shows with `watch`; `agent` and
  `terminals` carry steps and output only for what it watches. `loading`
  says the conversation is not whole yet.

## 0.6.0 - 2026-12-30

### Added

- The sign-in has one panel: the steps (open the page or copy its link, then
  give the code), **Cancel**, and the code of Codex's device login with
  **Copy code**. The code can be given without opening the page here. The
  panel survives a reload, and a sign-in given up is not an error.
- A form of the agent can ask for a text (a `string` field with no list of
  values), which is answered in words.
- `/login` and `/logout` in the conversation of an agent that has ways to sign
  in: the first offers them again, the second sends `auth/logout`.
- The helper drawer loads earlier steps on demand, starting with the latest 30.
- The editor offers **Revert** when a file has unsaved changes. On touch screens its
  bar and its Save and Revert buttons are larger.
- On touch screens, hold a tab to move it; the other tabs make room as it
  moves. Drag a nested file onto the root of the file tree to move it there.
- Active tabs, sessions and search results have a **⋯** button for their
  actions on both desktop and touch screens.
- A conversation stops following new messages once you scroll up. **Latest**
  takes you back to the end.
- The model and the effort can be changed while the agent works. The choice
  applies from the next message and shows once the agent accepts it.
- `acp_mode_locked = false` on a command makes `acp_mode` the mode its sessions
  start in, which the person can change. By default the mode stays locked.

### Fixed

- Session questions stay separate from sign-in forms, including while a login
  is pending. A late cancellation of an older login preserves the current form.
- Login code forms work without an accompanying page, and retain the entered
  code when the connection is unavailable. Starting a new sign-in discards
  the previous code and prevents stale tabs from answering the new request.
- Expanding a tool call shows the entire file, including in the helper drawer.
  New results stay visible when older history loads.
- A conversation keeps its place when you come back to its tab.
- A helper that waits for its own background commands or helpers stays in the
  list of work and in the bar. Before, it disappeared until it went on.
- The send and stop buttons of the chat take taps around them, and are
  centered in the input box. The sidebar header is centered too.

### Changed

- Conversations open with the latest 40 turns. The browser loads older turns
  as you scroll up and releases distant turns after a delay. It requests long
  tool inputs and results when you expand the preview. In a session with 213
  turns, the initial message shrank from 2.2 MB to 0.2 MB.
- **Reload open tabs after upgrading.** The server sends incremental updates
  in `turns` and includes `first` and `total` in `state`. The browser requests
  details with `range`, `agent_range` and `tool`, and includes the login request
  ID when answering a sign-in prompt.
- An agent that opens a session without a login (Claude's adapter) keeps what it
  said about its login: the sign-in bar stays until it says it is signed in.
  Before, opening the session marked it as signed in.
- Tabs keep room for their titles. Scroll the tab strip with a touch gesture,
  a trackpad or the mouse wheel. The scrollbar is hidden.
- On touch screens: the tab bar is taller, the sidebar closes when you tap
  outside it, scrollbars are hidden, and terminals keep 10,000 lines of
  scrollback instead of 50,000.
- Clicking the frame or the title of a helper's window closes it. A wheel turns
  while its earlier steps load.
- The browser groups streaming draft updates into one redraw per frame.
- Updated Rust dependencies
  (rustls 0.23.49, hyper 1.13.1, hyper-util 0.1.23, tokio 1.55.1, reqwest
  0.13.6, serde 1.0.230, rand 0.10.5, zip 9.10.1 among them), walkdir 3, and
  CodeMirror view 6.44.5, YAML 6.1.4 and Java 6.0.3.
- ZIP downloads and text searches open files relative to the selected folder.
  They skip files if a directory below it becomes a symbolic link during the walk.
- Builds use Rust 1.101.0. CI checks run on Node.js 26 and Python 3.14, the
  browser tests on Playwright 1.66.1.
- TLS now uses `aws-lc-rs` instead of `ring`, which rustls 0.23.48 deprecates for
  lacking post-quantum key exchange. `aws-lc-rs` was already built for the
  JWT checks, so no new dependency is added.

## 0.5.0 - 2026-12-10

### Upgrading

- The daemon protocol is now 8: a session can carry how it opens (a new
  conversation, or an earlier one to resume or copy), its MCP servers and its
  providers. The daemon of 0.4.0 replaces itself when codeenv starts, keeping
  its terminals.
- The conversation view of a terminal is removed. A configuration that has
  `mode = "chat"`, `agent = true` on a command, or a `[chat]` section no longer
  loads: delete them, and use `mode = "acp"` for an agent that speaks the Agent
  Client Protocol (see [docs/acp.md](docs/acp.md)). A terminal that runs an
  agent is a plain terminal again.

### Removed

- The conversation view of a terminal (`mode = "chat"`), its gateway
  (`[chat]`, `ANTHROPIC_BASE_URL` set for agent terminals), the adapter that
  read Claude's requests, and `docs/chat.md`. They stay in the history of the
  repository (0.4.0).

### Added

- Signing in from an agent session: when the agent says it is signed out, a bar
  offers its ways to sign in, and a page it asks the person to open (Codex's
  device code) is a menu with a link.
- The box of an agent session lists the agent's commands when a message starts
  with `/`, and the status line shows what the last answer read and wrote.
- `[[buttons.providers]]`: where the agent sends its model requests
  (`providers/set`, a proposal both adapters implement).
- `[[buttons.mcp]]`: MCP servers (a program or a URL) given to the sessions of
  an `acp` command. See [docs/acp.md](docs/acp.md).
- Starting a session from an agent command has an **Earlier conversation…**
  choice: the agent's conversations in that folder, to **Resume** with their
  history or to **Fork** (always, and forced when a session here holds it). See
  [docs/acp.md](docs/acp.md#earlier-conversations). `GET /api/acp/sessions` and
  the `resume` field of `POST /api/terminals` are new.

### Changed

- The bar at the top of the page is gone, on every screen. The machine name,
  the search and the help are at the top of the sidebar (and in its rail when it
  is folded); the button for the sidebar is at the start of the tabs; commands
  start from the **+** of the tabs. On a narrow screen a button folds the tabs
  to a strip, and the bar of a conversation is thinner.
- The background work of an ACP session (helpers, commands) is no longer a box
  between the conversation and the message field. Two small buttons in the
  status line, by the cost, open the list of the helpers and the list of the
  commands in a drawer (a dot says something works), with what works first and
  the latest that ended. Above the status line, one bar across the width shows
  each helper that works; it goes when the helper ends, unless its window is
  open. Choosing an item shows its detail in the drawer, the conversation
  staying in view; a cross at the top right closes the drawer, and **Clear**
  removes what ended from a list. The lists come back with the page.
  A helper that works shows a spinner; a command that goes on, a still dot.
- In the message box of an ACP session, the up and down arrows go back through
  the messages sent in the session.
- The dot of a tab and of a session in the list has the color of the command
  that started it, as its pill does.
- On a narrow page, the folder, model, effort, text size and mode are behind a
  button instead of a row that scrolled sideways.

### Fixed

- A tab needed two taps on an iPhone, the first counting as a hover.

- The commands of the agent were read only from updates; both adapters send
  them with the answer that opens the session.
- The end of a conversation stays in view when the on-screen keyboard opens.
- The helpers of a Codex session are shown too: Codex starts them without
  listing them as background work, so only those the agent listed were shown.
- The conversation, the bar and the drawer of the background work are redrawn
  only for what changed. A turn that did not change keeps its elements, so a
  click on a button, **Back** or the bar is no longer lost while the text
  updates.
- A long command in a conversation wraps and is shown whole, instead of being
  squeezed into a box with scrollbars.
- The spinners keep turning while the text streams: they no longer restart at
  every update.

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
  `docs/chat.md` (available in the 0.4.0 source). It shows sub-agents under their call, slash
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
