# ACP sessions

An experimental way to run a coding agent that speaks the
[Agent Client Protocol](https://agentclientprotocol.com) (ACP). The session is
a conversation, not a terminal: there is no screen to read and no keys to
press. The agent sends its messages, tool calls and questions as structured
data, and codeenv draws them with the same chat page as the
[conversation view](chat.md). The two work side by side: a command chooses
which one it opens.

```toml
[[buttons]]
name = "Claude (ACP)"
mode = "acp"
cwd = "~/work"
command = "claude-agent-acp"   # the adapter, any command that speaks ACP on stdio
```

`mode` is `terminal` (the default), `chat` (a terminal with the conversation
view) or `acp`. The ACP adapter for Claude Code is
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
- codeenv asks for protocol version 2 and follows the version the agent
  answers with, which the log records, so a conversation is rebuilt the same
  way after a restart. With version 2 the agent says itself whether it works
  (`state_update`) and which commands and helpers go on in the background;
  with version 1 codeenv has to guess from what it receives. Claude's adapter
  (0.115 and later) and the current Codex adapter (`@agentclientprotocol/codex-acp`)
  speak version 2. The parts only an adapter provides are named in
  [What it shows](#what-it-shows): the markers `_claude/origin`,
  `SubagentHandback` and `SendMessage` of Claude's adapter in version 1.
- The session appears in the Sessions list, can be shared, renamed and ended
  like a terminal, and follows the same visibility rules.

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
  directions, and the agent's task list.
- A permission request is a menu with the options the agent gives, with the
  plan or the change to a file when the agent attaches one. Stop declines it
  and cancels the turn.
- The questions the agent asks with its question tool, as cards in the
  conversation: pick an option, tick several, or write an answer. The agent
  sends them as a form (`elicitation/create`), which codeenv shows one
  question at a time and returns whole. Other forms (text fields, links to
  open) are cancelled. If codeenv restarts while a question waits, the answers
  given so far are asked again.
- Helper agents (sub-agents). The Claude adapter marks the tool calls of a
  helper with the call that started it (`_meta.claudeCode.parentToolUseId`),
  and its report arrives as a `SubagentHandback` call. The page keeps them
  under the call that started the helper, as the [conversation view](chat.md)
  does, and the report is the result of that call. The adapter does not stream
  a helper's own text. A helper that works in the background is
  not in the text while it works: it is listed under the conversation, with
  what it does now, and can be written to from there. Its call comes back in
  the text, with its report, once it is done. The protocol has no way to write
  to a helper, so codeenv
  asks the agent that started it to pass the message on with its own
  `SendMessage` tool, which uses the name the agent gave the helper. A helper
  that runs in the foreground cannot be written to: the agent waits for it.
  A command the agent starts in the background is marked as such in the text.
  When it ends, or a helper reports, the Claude adapter goes on by itself with
  no message of yours to answer. The page shows it as working (with the Stop
  button) until the adapter's own marker of the end of a turn
  (`_claude/origin`), and what it wrote then becomes a turn of the
  conversation. An agent that has no such marker is not shown as working in
  that case, because nothing says when it stops.
  With protocol version 1 the protocol does not say when it ends, so there is
  no list of the commands that still run. With version 2 the agent lists the
  commands and helpers that go on in the background (`state_update`): they
  are shown under the conversation, a command with what it printed, and each
  has a **Stop** button when the agent can cancel it (`terminal/cancel`,
  `session/cancel` for a helper). The conversation rests (no Working, no Stop
  at the bottom) while they run.
- The **mode** of the session, from the list the agent offers (for Claude:
  Manual, Accept edits, Plan, Auto, Bypass permissions). It decides how often
  the agent asks before it acts. The names are the agent's own: the protocol
  does not define them.
  Set `acp_mode` on the command to start the session in a mode and keep it
  there: codeenv asks for it once the session is open, the selector is locked,
  and the server refuses any change. If the agent does not offer that mode,
  its own default applies, and the selector stays locked. For Claude,
  `acp_mode = "bypassPermissions"` is what `--dangerously-skip-permissions`
  did: a command line flag of Claude Code does not reach the adapter.
- The size of the text: larger than the rest of the page by default, with
  **A−** and **A+** at the top of the conversation (the percentage resets it).
  The choice is kept by the browser, for every conversation.
- The **model** and the **effort** (reasoning level), as lists at the top of
  the conversation, when the agent offers them as session settings (Claude and
  Codex do). They apply from the next message, so they wait while the agent
  works. The values are the agent's own. Other settings (Claude's fast mode,
  for example) are left to the agent's own commands. A command can start its
  sessions with a model and an effort (`acp_model`, `acp_effort`: the value or
  the name the agent shows), which the person can change afterwards. One the
  agent does not offer is ignored.
- An error of the agent comes with its reason when it gives one: "Internal
  error: The model is not supported…" instead of "Internal error".
- The folder the agent was started in, at the top of the conversation (the
  end of a long path; the whole path is in its tooltip). It cannot change
  during the session.
- The context used, the cost, and the limits of the plan, as the agent
  reports them. They come from the protocol: the [gateway](chat.md) is not
  involved.
- Files attached to a message: a picture of up to 5 MiB goes inside the
  message, any other file is passed as a link to where it was stored under
  `data_dir/uploads`, which the agent reads itself.

## Limits

- codeenv offers the agent nothing in return but forms for its questions: no
  file access and no terminals of its own. The agent uses its own tools, with the permissions of the
  service's Unix account, like any program started here.
- A session has no terminal. A command that exists only in an agent's text
  interface (a slash command that opens a menu, a login) is not available.
- The log is a plain copy of the conversation, including pictures, in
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
