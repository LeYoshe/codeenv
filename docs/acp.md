# ACP sessions

An experimental way to run a coding agent that speaks the
[Agent Client Protocol](https://agentclientprotocol.com) (ACP). The session is
a conversation, not a terminal: there is no screen to read and no keys to
press. The agent sends its messages, tool calls and questions as structured
data, and codeenv draws them as a conversation.

```toml
[[buttons]]
name = "Claude (ACP)"
mode = "acp"
cwd = "~/work"
command = "claude-agent-acp"   # the adapter, any command that speaks ACP on stdio
```

`mode` is `terminal` (the default) or `acp`. The ACP adapter for Claude Code is
[`@agentclientprotocol/claude-agent-acp`](https://github.com/agentclientprotocol/claude-agent-acp).
It runs under the account of the codeenv service and uses that account's
Claude login. Install it and pin its version; do not use a command that
fetches the latest release each time a session starts.

For Codex, use [`@agentclientprotocol/codex-acp`](https://github.com/agentclientprotocol/codex-acp),
which runs on Codex's app server and follows its releases. It is installed with
npm (it needs Node.js) and carries its own `codex`. Do not use the older
`zed-industries/codex-acp`: its development moved, and its last release is
built on an old Codex that cannot reach the newer models of a ChatGPT account.
Which models appear depends on the adapter's Codex, not on codeenv.

## How it works

```
browser ◄── WebSocket ──► codeenv ◄── unix socket ──► ptyd ◄── pipes ──► agent
         conversation        follows the log           keeps the log
```

- The agent is a child of the terminal daemon, like a shell, started with
  pipes instead of a terminal. It survives restarts of codeenv and the daemon
  replacing itself with a newer binary.
- The daemon appends every message to a log, in order, and codeenv follows it.
  After a restart, codeenv reads the log from the start and rebuilds the
  conversation without resending the requests already recorded. A request
  logged just before a failed pipe write may not have reached the agent. See
  [Pipe sessions](protocol.md#pipe-sessions).
- codeenv opens the session itself (`initialize`, then `session/new` in the
  command's folder) and sends each message of the person as `session/prompt`.
  To start from an earlier conversation of the agent it sends `session/resume`
  instead, with `replayFrom: start`, so the history comes back as updates (see
  [Earlier conversations](#earlier-conversations)).
- codeenv speaks ACP protocol version 2 and no other. An agent that answers
  `initialize` with another version ends the session with a notice to update
  its adapter. The agent says itself whether it works (`state_update`) and
  which commands and helpers go on in the background. Claude's adapter (0.115
  and later) and the current Codex adapter (`@agentclientprotocol/codex-acp`)
  speak it. Version 1 was followed until 0.4.0 was prepared; it is in the
  history of the repository.
- The session appears in the Sessions list, can be shared, renamed and ended
  like a terminal, and follows the same visibility rules.

## Earlier conversations

An agent keeps its conversations on its own, and ACP can list and take them up
again. When you start a session from an agent command, the dialog has a
**New conversation** / **Earlier conversation…** choice. The second opens the
list of the agent's conversations in that folder, the latest first, with their
title and date. The list is read only then, by starting the command for a
moment and asking `session/list` (the same command and folder as the session,
with the same access checks), so it takes a second or two; the dialog keeps its
size meanwhile.

- **Resume** takes the conversation up where it stopped: `session/resume` with
  the history replayed, so it is in the log and in the page like any other.
  The session keeps the conversation's own model and effort; the mode set by
  the configuration still applies. The session is named after the conversation
  unless you give a name.
- **Fork** is a box that can be ticked for any conversation: `session/fork`
  makes a copy, which is then resumed to replay it, and the original is left as
  it is. It is ticked and fixed when a session here already holds the
  conversation (two sessions would write to the same one).
- An agent that no longer has the conversation ends the session with a notice.
  A conversation that another program holds (the agent started in a terminal
  outside codeenv, say) cannot be told from a free one.

Both Claude's adapter and Codex's announce what is needed (`session/list`,
`session/resume` and `session/fork`; ACP v2 makes the first two part of any
agent that has sessions, and `session/fork` is still a draft feature). The
agent decides how long it keeps a conversation and what it lists.

## Logging in to the agent

An agent can ask for a login before it opens a session (Codex does). It lists
the ways it accepts in its answer to `initialize`. codeenv tries, in order, the
ones that read the environment of the agent's own process (for Codex,
`CODEX_API_KEY`, then `OPENAI_API_KEY`), then asks for the session again. Set
the variable in the command, for example
`command = "OPENAI_API_KEY=… ~/acp/codex-acp/2.13.0/node_modules/.bin/codex-acp"`
(with Node.js in the `PATH`). The agent may
keep what it was given: Codex writes the key to `~/.codex/auth.json` of the
service's account. A login that needs a browser (ChatGPT) is not something
codeenv can do: log in on the machine with the agent's own tools first. When
no way works, the session stops and says what to set.

The key in the command is readable by anyone who can read the configuration,
and in the environment of the agent. Prefer logging in on the machine when the
agent allows it.

## What it shows

- Messages, reasoning, tool calls with their results, images in both
  directions, and the agent's task list. The page starts with the latest 40
  turns and loads older turns as you scroll up. It follows new messages until
  you scroll up; **Latest** goes back to the end. A conversation keeps its
  place while you are on other tabs. Open a tool call and choose
  **Show everything** to fetch the full text of a long input or result.
- A permission request is a menu with the options the agent gives, with the
  plan or the change to a file when the agent attaches one. Stop declines it
  and cancels the turn.
- The questions the agent asks with its question tool, as cards in the
  conversation: pick an option, tick several, or write an answer. The agent
  sends them as a form (`elicitation/create`), which codeenv shows one
  question at a time and returns whole. A string field without choices accepts
  free text. Unsupported fields, such as numbers, cancel the form. URL requests
  are handled separately for sign-in (see below). If codeenv restarts while a question waits, the
  answers given so far are asked again.
- Helper agents (sub-agents). A helper is a session of its own, announced by
  the agent (`subagent_update`), with its instructions and its report as
  messages between the sessions. The page keeps it under a call in the
  conversation. The call shows the latest 30 steps and the final report.
  The page gets a helper's steps only while it shows them, in an open call or
  in the drawer; otherwise it gets its title and whether it works.
  To see earlier steps, open the helper in the drawer and scroll up or
  choose **Load earlier steps**. A helper that
  works in the background is not in the text while it works: it is in the
  list of background work (below), and its call comes back in the text, with
  its report, once it is done. A helper that is idle while its background
  commands or its own helpers run stays in the working list until they finish
  or the helper stops with an error or cancellation.
- The helpers and the work that goes on in the background. Every helper of the
  session is shown, whether the agent says it works in the background (Claude
  does) or not (Codex starts its helpers without saying so). The commands that
  go on after the turn are the ones the agent lists (`state_update`). Three
  things show it, from the quietest:
  - Two small buttons in the status line, next to the cost: the helpers (what
    works and what ended) and the commands. The buttons are always there,
    empty or not. A small dot on a button says something works; there is no
    number. A button opens one list in a drawer
    over the conversation; a second click, the cross at the top right, or Esc
    closes it. What works comes first, then the latest that ended, dimmed (20
    helpers, 10 commands). **Clear** removes what ended from that list.
  - Above the status line, one bar across the width for each helper that
    works (up to four; "+N" opens the list). A click on a bar opens that
    helper's detail, and a second click closes it. When the helper ends, its bar goes, unless its window is
    open: the window stays open until you close it, and so does its bar.
  - A command that goes on shows a still dot, since it is a state, not an
    activity; only a helper that works turns.

  Choosing an item shows its detail in the drawer, the conversation staying in
  view: a helper's steps, or what a command printed (its last 2,000
  characters, sent only while the detail is open), with a **Stop** button
  when the agent can cancel it (`terminal/cancel`, `session/cancel` for a
  helper). **Back** or Esc returns to the list if you started there. Esc
  closes a detail opened from a bar. You can also close the drawer with
  the cross or by tapping its header or the conversation. The daemon's log
  keeps what ended, so the lists come back with the page; what you remove with
  the cross is remembered by the browser. The conversation rests (no Working,
  no Stop at the bottom) while they run, and works again when the agent goes on
  by itself.
- A helper cannot be written to: the protocol has no way to do it. The person
  can only stop it.
- The **mode** of the session, from the list the agent offers (for Claude:
  Manual, Accept edits, Plan, Auto, Bypass permissions). It decides how often
  the agent asks before it acts. The names are the agent's own: the protocol
  does not define them.
  Set `acp_mode` on the command to start the session in a mode and keep it
  there: codeenv asks for it once the session is open, the selector is locked,
  and the server refuses any change. If the agent does not offer that mode,
  its own default applies, and the selector stays locked. With
  `acp_mode_locked = false`, the session only starts in that mode and the
  person can choose another. On restart, codeenv keeps that choice if the
  command still allows changes. It matches commands by name and initial mode.
  If no command matches or any match requires a lock, codeenv locks the
  session and requests its configured mode again if needed. For Claude,
  `acp_mode = "bypassPermissions"` is what `--dangerously-skip-permissions`
  did: a command line flag of Claude Code does not reach the adapter.
- The messages you sent in this session, with the up and down arrows in the
  message box (from its first or last line, as in a terminal). What you were
  writing comes back at the end. The log keeps them, so they are there after a
  reload.
- The size of the text: larger than the rest of the page by default, with
  **A−** and **A+** at the top of the conversation (the percentage resets it).
  The choice is kept by the browser, for every conversation.
- The **model** and the **effort** (reasoning level), as lists at the top of
  the conversation, when the agent offers them as session settings (Claude and
  Codex do). You can change either setting during a turn. The lists show
  the values the agent confirms for the next message. Other settings (Claude's fast mode,
  for example) are left to the agent's own commands. A command can start its
  sessions with a model and an effort (`acp_model`, `acp_effort`: the value or
  the name the agent shows), which the person can change afterwards. One the
  agent does not offer is ignored.
- An error of the agent comes with its reason when it gives one: "Internal
  error: The model is not supported…" instead of "Internal error".
- The folder the agent was started in, at the top of the conversation (the
  end of a long path; the whole path is in its tooltip). It cannot change
  during the session.
- The context used and the cost, as the agent reports them, and what the
  last answer read (↑, with the cache) and wrote (↓) when the agent says it
  (the end-of-turn `usage` of the draft protocol; Claude's adapter and Codex's
  send it). They come from the protocol.
- The agent's **commands**: when a message starts with `/`, the box lists the
  commands the agent announced (`available_commands_update`), narrowed as you
  type. The arrows choose, **Tab** (or **Enter**, if the name is not complete)
  fills in the name, **Esc** closes the list. A command is sent as the text of
  the message; the agent decides what it does. One that opens a menu in the
  agent's own text interface has no equivalent here.
- **Signing in.** When the agent says it is signed out (`auth/status_update`),
  a panel above the box offers the ways it announced (`authMethods` of type
  `agent`; Codex has ChatGPT, ChatGPT with a device code, and an API key; the
  adapter of Claude has a Claude subscription and the Anthropic Console, see
  below). A choice sends `auth/login`. When the agent asks the person to sign
  in on a page (`elicitation/create` in `url` mode, tied to the login request),
  the panel shows the steps at once: the agent's words, **Open the page** (a
  web page only, a plain link), **Copy link** (for a page to open on another
  device, with the link itself to select), and, when the agent asks for the code
  the page shows in a form of one text field, a field for it. A code form is
  also shown when the agent sends no page. Opening the
  page, copying its link, or giving the code answers the agent's request, so
  the code can be given without ever opening the page here. **Cancel** gives
  the sign-in up: it withdraws what the agent asked and cancels the login
  (`$/cancel_request`), and is not an error. What the panel shows comes from
  the log, so it is the same after a reload and in every tab. Starting a new
  sign-in invalidates the previous form in all tabs. Codex's device
  login puts its code only in its words (`enter this code: ABCD-1234`): the
  panel shows it whole with **Copy code**. Ways that need a callback on the
  machine of the agent (Codex's plain ChatGPT login, `chat-gpt`, which listens
  on `localhost`) are offered only when the page itself is served from
  `localhost`: use the device code. A method that announces `_meta.<id>`
  (Codex's `api-key`) gets a field for the key; it is sent in the
  `_meta.<id>.apiKey` of `auth/login`, which is what that adapter reads. The
  request is part of the session's log, which only the Unix account of the
  service can read, like the login file the agent writes itself. A login that
  failed is told in the panel until the person is signed in. An agent that
  refuses to open a session before a login of the person (`-32000`) keeps the
  session waiting with the same panel. Each agent process keeps its own idea of
  the login: signing in or out in one session does not change another one,
  which asks for its own login. A login that needs no person goes through the
  environment (`env_var` methods).

  For an agent that has ways to sign in, the page adds two commands to the list
  of `/`: **/login** offers the ways again (to sign in as someone else) and
  **/logout** sends `auth/logout`. Claude Code's own `/login` and `/logout` do
  nothing over ACP, and an agent's command of the same name wins.

  Claude's adapter announces these ways (`claude-ai-code`, `console-code`) only
  from the version that runs `claude auth login` itself; before it, it has only
  ways that run in a terminal, which codeenv does not offer.
- **Long conversations.** The page has the end of a conversation (the last 40
  turns), not all of it, so a session of thousands of turns opens at once. When
  the person scrolls up to what is not there, the page asks for it, 30 turns at
  a time, and the turn being read stays where it is. What is far from the screen
  and has not been read for a while (45 seconds), or what exceeds 150 turns
  before the end, is let go: a blank of the height it had stands in, so the
  scrollbar stays true, and it is fetched again if the person comes back. The
  end of the conversation is never let go, nor what is near the screen. A turn
  that changes is sent alone; a turn the page does not have is fetched fresh
  when it is scrolled to. A turn of many steps (an agent that works alone can
  make thousands of calls in one) comes with its last 40 steps, and
  **Load earlier steps** fetches the ones before, 40 at a time. While the agent
  works, only the steps of its answer that changed are sent and drawn again;
  the steps that leave the last 40 are no longer updated until the turn ends.
  The long texts of a call (the file it wrote, the
  output of a command: more than 8,000 characters) are cut when sent, and the
  call says so with a button, **Show everything**, that fetches it whole. The
  content of a step is drawn when it is opened. None of this changes the log
  of the session or what the agent sees. The history of the messages of the
  box (the arrows) goes as far back as the turns that are loaded. While
  codeenv reads the log of a session again (after it starts), or while the
  agent replays an earlier conversation it takes up, the page says the
  conversation is loading and gets it once it is whole.
- **MCP servers** for the sessions of a command, in the configuration:

  ```toml
  [[buttons]]
  name = "Claude (ACP)"
  mode = "acp"
  command = "claude-agent-acp"

  [[buttons.mcp]]                 # a program the agent starts
  name = "files"
  command = "/usr/local/bin/files-mcp"   # an absolute path
  args = ["--read-only"]
  env = { TOKEN = "…" }

  [[buttons.mcp]]                 # a server the agent reaches
  name = "docs"
  url = "https://mcp.example.com/mcp"
  headers = { Authorization = "Bearer …" }
  ```

  They are passed with `session/new`, `session/resume` and `session/fork`.
  A kind the agent did not announce (`capabilities.session.mcp`) is left out.
  The values are kept with the session by the daemon (they are in its state
  file) and are never sent to the browser.
- **Providers**: where the agent sends its model requests, for a gateway of the
  company or another cloud. It follows the proposal "Configurable LLM
  Providers", which Claude's and Codex's adapters implement (`providers/list`
  shows `main` for Claude, `openai` for Codex):

  ```toml
  [[buttons.providers]]
  id = "main"                      # as the agent names it
  api_type = "anthropic"           # one it supports: anthropic, bedrock, vertex…
  base_url = "https://gateway.example.com/anthropic/v1"
  headers = { Authorization = "Bearer …" }
  ```

  The settings are sent with `providers/set` before the session opens, and the
  session waits for the answers; an agent that refuses one ends the session
  with its reason. An agent without `providers` ignores them. They are kept
  and hidden like the MCP servers.
- Files attached to a message: a picture of up to 5 MiB goes inside the
  message, any other file is passed as a link to where it was stored under
  `data_dir/uploads`, which the agent reads itself.

## Protocol and what is not

What a session does, by where it comes from. The protocol is the one of
[agentclientprotocol.com](https://agentclientprotocol.com), version 2.

**In the stable protocol**

- Opening: `initialize`, `session/new`, `session/resume` with `replayFrom`,
  `session/list`; login with `auth/login` (an agent that
  answers `-32000` before a session opens).
- The conversation: `session/prompt` (text, pictures, links to files),
  `session/cancel`, the updates for messages, thoughts, tool calls, plans,
  `session_info_update`, `usage_update` (context, cost), `state_update`
  (running, idle, what goes on in the background), `subagent_update`,
  `terminal_update`, `available_commands_update`, `replay_complete`.
- The agent's questions: permissions and forms (`elicitation/create`).
- Settings: `session/set_config_option` for the mode, the model and the effort
  (which the agent names itself); `mcpServers` of `session/new` and
  `session/resume`; stopping a helper or a command (`session/cancel` on the
  helper, `terminal/cancel`) when the agent says it can.
- Commands: `/name` is plain text in `session/prompt`; the list comes from
  `availableCommands`, in the answer that opens the session and in updates.

**In the draft protocol or a proposal (RFD)**

- `session/fork`, and the cursors that would fork at a turn (`cursor_update`:
  read, never shown, no adapter sends them yet).
- The `usage` of the end of a turn (what the last answer read and wrote).
- `providers/set` (see above). `providers/list` is not used.

**Particular to an adapter**

- Codex marks the free answer and the "none of these" choice of a question in
  `_meta.codex`; the page reads them to draw one answer, not two fields.
- Codex does not list its helpers in `background`. They are known from
  `subagent_update`, which is in the protocol; the adapter just does not repeat
  them where the protocol would have them.
- The names of modes, models and efforts (`bypassPermissions`,
  `agent-full-access`, `gpt-5.4`) are the agent's.
- A command that opens a menu in the agent's own interface has nothing to
  show here. When an agent offers sign-in methods, codeenv handles
  `/login` and `/logout` itself.

**Particular to codeenv, not protocol**

- The daemon, its log, a session that survives restarts, sharing, the access
  checks.
- The buttons and the drawer for helpers and commands, the ones that ended
  recently, **Clear**, the history of messages (arrow up), the zoom.
- Which conversation another session here holds (the agent cannot tell), and
  the list of earlier conversations read by starting the command beside the
  session.
- The configuration (`acp_mode`, `acp_mode_locked`, `acp_model`, `acp_effort`, `[[buttons.mcp]]`,
  `[[buttons.providers]]`): the protocol carries the values, not where they
  are written.

## Limits

- codeenv offers the agent forms and web links for its questions and sign-in: no
  file access and no terminals of its own. The agent uses its own tools, with the permissions of the
  service's Unix account, like any program started here.
- A session has no terminal. A command that exists only in an agent's text
  interface, such as a command that opens a terminal menu, is unavailable.
- The log is a plain copy of the conversation, including images and
  any sign-in codes exchanged with the agent, in
  `<data_dir>/ptyd.pipes/` (mode `0600`). It grows with the session, and codeenv
  reads all of it when it restarts. It is removed when the session is closed.
- When the agent stops on its own, the session stays in the list, marked
  `ended`, with its conversation and the end of its error output, until it is
  closed. It cannot be resumed: start a new one. An upgrade of the daemon does
  not carry an ended session over.
- Anyone who can see the session can write to it, as for a terminal. The
  agent decides what it does with what it is told.
- It is experimental. Agents implement the protocol to different degrees.
  What the page shows depends on what the agent sends.
