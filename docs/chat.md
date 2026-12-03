# Conversation view

An experimental chat view of a terminal, closer to a desktop assistant than to
a console. Each terminal gets a **Terminal | Chat** switch; the terminal view
is unchanged. Only commands with `mode = "chat"` in `[[buttons]]` get it (`agent = true`, the name used in 0.3.0, still works);
other terminals have no switch. Once enabled, such a terminal opens on the
chat, and the browser remembers the view chosen for each terminal. Only Claude
Code is supported. For an agent that speaks the Agent Client Protocol, see
[ACP sessions](acp.md).

It is off by default:

```toml
[chat]
enabled = true
keep = false
```

## How it works

```
agent in a terminal ──► gateway (loopback) ──► model API
                            │ reads the traffic
                            ▼
                   adapter ──► common format ──► browser (chat view)
terminal screen ──► menu detection ───────────────┘
browser ──► text typed into the terminal (messages, choices, Esc)
```

- With `chat.enabled`, codeenv starts a gateway that listens on loopback only,
  on its own port (`chat.listen`; by default a free port, which is written to
  `<data_dir>/chat-gateway.port` and reused after a restart, because running
  agents keep the address in their environment). It is not reachable through
  the tunnel.
- A terminal started by a command with `mode = "chat"` has `ANTHROPIC_BASE_URL` set to
  `http://127.0.0.1:<port>/<terminal id>/anthropic`. The agent's requests go
  to the gateway, which sends them on to `chat.anthropic_upstream` and returns
  the response as it arrives. Credentials travel in the request headers and
  are passed on unchanged: a subscription login keeps working, and the
  gateway holds no key and logs no header.
- An adapter per agent (`src/chat/anthropic.rs`) turns each request and each
  streamed response into one format (`src/chat/model.rs`): turns made of text,
  reasoning, pictures, tool calls with their results, and questions with
  options. The browser draws that format and knows nothing about any agent.
- Menus drawn by the agent in the terminal (permissions, trust in a folder)
  do not cross the model API. They are read from the terminal screen
  (`src/chat/menu.rs`) and shown as buttons. A question the agent asks with its
  question tool is matched to the menu on screen, so choices in the chat press
  the right key in the terminal.
- What you type in the chat is pasted into the terminal and submitted. A
  picture is stored under `<data_dir>/uploads/<terminal id>/` and its path is
  typed first, which Claude Code turns into an attachment.

## What it shows

- **Messages** with Markdown, reasoning (folded), and the agent's tool calls
  as lines that open to the command, the diff, or the output. Consecutive
  calls fold into one line once they are done.
- **Questions** the agent asks with its question tool, in each form Claude
  Code draws: one choice (with descriptions, or with a preview of each option),
  several choices to tick and submit, and several questions in a row followed by
  their review. A click presses the matching key in the terminal. Other
  menus (permissions, trust in a folder, approval of a plan) appear above the
  message box with their options as buttons.
- **Sub-agents** under the call that started them, with their own steps, a
  working indicator, and a box to write to them. The agent that started it
  passes the message on with its `SendMessage` tool, which is the supported
  way; typing into a sub-agent from the terminal would leave the terminal on
  that agent's screen. It works while the sub-agent runs.
- **Slash commands and compaction** as lines like tool calls: `/context` opens
  to what it printed, and a compacted history appears as one line holding the
  summary.
- **Files and pictures** you attach (any type, up to 100 MiB). A picture is
  shown in the message; another file appears as a chip. The agent gets the
  path.

## What it keeps

Conversations stay in memory, and a terminal's conversation is dropped when
the terminal is ended. A restart of codeenv empties them, and the view fills
again at the next message, because each request carries the whole
conversation.

With `chat.keep = true`, each conversation is written to
`<data_dir>/conversations/<terminal id>.json`, and its pictures to
`<data_dir>/conversations/media/`. They survive a restart and the end of the
terminal, and nothing deletes them: remove the files when they are no longer
wanted. They hold everything said to the model, including file contents.
Files attached from the chat are kept in `<data_dir>/uploads/` in both modes.

## Limits

- At most 256 conversations are retained in memory at once. Ended terminals
  are released within about 30 seconds after their requests and views finish;
  saved files remain on disk when `chat.keep = true`. At capacity, new chat
  views are unavailable, but terminals and model requests still work.
- It is a reconstruction. It reads traffic and a screen, both of which change
  with the agent's versions. Tool names, the text of internal prompts, and the
  look of menus are assumptions in the adapter. The terminal is the
  reference.
- Terminals started before `chat.enabled`, or by another codeenv, are not
  connected, and an agent started with its own `ANTHROPIC_BASE_URL` bypasses
  the gateway.
- A sub-agent is shown as working while it has a request in flight or is
  waiting for the tools it called. One that was stopped from the terminal can
  look as if it still works.
- A menu is read from the screen. A menu type that is not known is still shown
  with its options, but its keys might be wrong: answer in the terminal then.
- Anyone who can see a terminal can type into it from the chat, like in the
  terminal. Any process on this machine can send requests to the gateway; requests
  can alter the displayed conversation and consume memory, disk, and upstream
  API resources using credentials supplied by the caller. The gateway port is
  excluded from browser port forwarding.
- Only Claude Code is supported. Another agent needs an adapter: a function
  that classifies a request, one that turns it into turns, and a decoder for
  its streamed response (see `StreamDecoder` in `src/chat/mod.rs`).
