"use strict";
// Experimental conversation view of a terminal. The server rebuilds the
// conversation from the agent's traffic (src/chat) in one format for every
// agent; this file only draws it and sends what the person types or picks.
// Everything is built with DOM nodes, never HTML strings, because the
// content comes from a model and from files that may be hostile.
(() => {
  const SVG = {
    chat: '<path d="M4 5h16v11H9l-5 4z"/>',
    term: '<path d="M5 7l5 5-5 5M12 18h7"/>',
    send: '<path d="M5 12l14-7-5 14-2-6z"/>',
    clip: '<path d="M21 11.5l-8.6 8.6a5.5 5.5 0 01-7.8-7.8l8.6-8.6a3.7 3.7 0 015.2 5.2l-8.6 8.6a1.8 1.8 0 01-2.6-2.6l7.9-7.9"/>',
    stop: '<rect x="6" y="6" width="12" height="12" rx="2"/>',
    chev: '<path d="M9 6l6 6-6 6"/>',
    check: '<path d="M5 12.5l4.5 4.5L19 7"/>',
    x: '<path d="M6 6l12 12M18 6L6 18"/>',
    read: '<path d="M14 3H7a2 2 0 00-2 2v14a2 2 0 002 2h10a2 2 0 002-2V8z"/><path d="M14 3v5h5"/>',
    edit: '<path d="M12 20h9"/><path d="M16.5 3.5a2.1 2.1 0 013 3L7 19l-4 1 1-4z"/>',
    shell: '<path d="M4 17l6-5-6-5M12 19h8"/>',
    folder: '<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>',
    search: '<circle cx="11" cy="11" r="7"/><path d="M21 21l-4.3-4.3"/>',
    fetch: '<circle cx="12" cy="12" r="9"/><path d="M3 12h18M12 3a14 14 0 010 18M12 3a14 14 0 000 18"/>',
    agent: '<rect x="4" y="8" width="16" height="12" rx="3"/><path d="M12 4v4M9 14h.01M15 14h.01"/>',
    list: '<path d="M9 6h11M9 12h11M9 18h11M4 6h.01M4 12h.01M4 18h.01"/>',
    tool: '<path d="M14.7 6.3a4 4 0 00-5.4 5.4L3 18l3 3 6.3-6.3a4 4 0 005.4-5.4l-2.5 2.5-2.4-.6-.6-2.4z"/>',
    ask: '<circle cx="12" cy="12" r="9"/><path d="M9.5 9.5a2.5 2.5 0 114 2c-.9.5-1.5 1.1-1.5 2M12 17h.01"/>',
    warn: '<path d="M12 9v4M12 17h.01"/><path d="M10.3 3.9L1.8 18a2 2 0 001.7 3h17a2 2 0 001.7-3L13.7 3.9a2 2 0 00-3.4 0z"/>',
    think: '<path d="M9 18h6M10 21h4M12 3a6 6 0 00-3.5 10.9c.6.5 1 1.2 1 2.1h5c0-.9.4-1.6 1-2.1A6 6 0 0012 3z"/>',
    terminal: '<rect x="3" y="4.5" width="18" height="15" rx="2.5"/><path d="M7.5 10l3 2.2-3 2.2M13 15h3.5"/>',
    sliders: '<path d="M4 6h8M18 6h2M4 12h2M12 12h8M4 18h10M20 18h0"/><circle cx="15" cy="6" r="2.2"/><circle cx="9" cy="12" r="2.2"/><circle cx="17" cy="18" r="2.2"/>',
  };
  const KIND_ICON = { read: "read", write: "edit", edit: "edit", shell: "shell", search: "search", fetch: "fetch", agent: "agent", plan: "list", todo: "list", other: "tool" };

  /** Tool names as the person reads them: [while running, when done]. */
  const KIND_VERB = {
    read: ["Reading", "Read"],
    write: ["Writing", "Wrote"],
    edit: ["Editing", "Edited"],
    shell: ["Running", "Ran"],
    search: ["Searching", "Searched"],
    fetch: ["Fetching", "Fetched"],
    agent: ["Running a sub-agent", "Sub-agent"],
    plan: ["Planning", "Plan"],
    todo: ["Updating the task list", "Task list"],
  };

  const MAX_OUTPUT = 20000;

  /** The end of a long path is the part that tells folders apart. */
  const shortPath = (path) => {
    const parts = path.split("/");
    return path.length > 36 && parts.length > 3 ? `…/${parts.slice(-2).join("/")}` : path;
  };

  /** The conversation of an agent session. It has no terminal, so this is the
   *  only view. */
  function mount({ container, id, element, toast, cwd = "", cwdTitle = "" }) {
    // The feed and the status are rebuilt on every update, which would restart a
    // spinner at the top of its turn and make it look stopped while text streams.
    // Each new one starts where the others are.
    const spinner = () => element("span", { class: "spin", style: { animationDelay: `-${Date.now() % 800}ms` } });
    const svg = (name) => element("span", { class: "ci", html: `<svg viewBox="0 0 24 24">${SVG[name] || SVG.tool}</svg>` });
    // ------------------------------------------------------------ state
    let ws = null;
    let retry = 0;
    let retryTimer = null;
    let visible = false;
    const conversation = { turns: [], draft: [], working: false, model: null, notice: null, menu: null, connected: false, agents: {}, ready: false, usage: null, commands: [], auth: null, modes: null, options: [], terminals: [] };
    const uploads = []; // attachments of the message being written

    // ------------------------------------------------------------- DOM
    const feed = element("div", { class: "chat-feed", role: "log", "aria-live": "polite" });
    // The status line: what the agent does, and on the right the cost and the two
    // quiet buttons for the background work (kept in place, so a click is not lost).
    const taskButton = (kind, label, icon) => element("button", { type: "button", class: `chat-taskbutton kind-${kind}`, hidden: true, "data-kind": kind, "aria-expanded": "false", title: label, "aria-label": label, onclick: () => toggleKind(kind) });
    const historyButton = taskButton("agent", "Helper agents: what works and what ended", "agent");
    const commandsButton = taskButton("terminal", "Commands that go on in the background", "shell");
    const statusText = element("span", { class: "chat-status-text" });
    const usageSpan = element("span", { class: "chat-usage", hidden: true, title: "Context used, what the last answer read (↑) and wrote (↓), and the cost, as the agent reports them" });
    const status = element("div", { class: "chat-status" }, statusText, element("span", { class: "chat-statusright" }, usageSpan, historyButton, commandsButton));
    const menuBox = element("div", { class: "chat-menu", hidden: true });
    // The work that goes on in the background (helpers, commands): a thin bar
    // above the message box, and a drawer that opens from it.
    const drawer = element("div", { class: "chat-drawer", hidden: true, role: "region", "aria-label": "Work in the background" });
    // Above the status line: one bar for each helper that works. Everything else
    // is behind the buttons in the status line.
    const taskBar = element("div", { class: "chat-taskbar", hidden: true, role: "group", "aria-label": "Helper agents now" });
    const tray = element("div", { class: "chat-tray" }, taskBar);
    // The drawer opens upward from above the bars, so the buttons in the status
    // line that open and close it stay in view.
    const drawerAnchor = element("div", { class: "chat-draweranchor" }, drawer);
    const chips = element("div", { class: "chat-chips", hidden: true });
    const input = element("textarea", {
      class: "chat-input",
      rows: "1",
      placeholder: "Message the agent…",
      "aria-label": "Message",
    });
    const fileInput = element("input", { type: "file", multiple: true, hidden: true });
    const sendButton = element("button", { class: "chat-send", title: "Send (Enter)", "aria-label": "Send" }, svg("send"));
    const stopButton = element("button", { class: "chat-stop", title: "Stop the agent (Esc)", "aria-label": "Stop", hidden: true }, svg("stop"), "Stop");
    const attachButton = element("button", { class: "chat-attach", title: "Attach files", "aria-label": "Attach files" }, svg("clip"));
    // The commands of the agent, offered when the message starts with "/".
    const slash = element("ul", { class: "chat-slash", role: "listbox", "aria-label": "Commands", hidden: true });
    // Shown while the agent says it is not signed in: the ways it announced.
    const signIn = element("div", { class: "chat-signin", hidden: true });
    const composer = element(
      "form",
      { class: "chat-composer" },
      slash,
      chips,
      element("div", { class: "chat-row" }, attachButton, input, stopButton, sendButton),
    );
    // How often an ACP agent asks before it acts: it names its own modes.
    // The model and the effort, as the agent offers them.
    const optionBar = element("div", { class: "chat-options" });
    const modeSelect = element("select", { class: "chat-session-mode", title: "How often the agent asks before it acts", "aria-label": "Mode", hidden: true });
    modeSelect.addEventListener("change", () => send({ t: "mode", id: modeSelect.value }));
    // The size of the text, kept for every conversation of this browser.
    const ZOOMS = [0.85, 1, 1.15, 1.3, 1.5, 1.75, 2];
    const DEFAULT_ZOOM = 1.15;
    const zoomKey = "codeenv.chat.zoom";
    let zoom = DEFAULT_ZOOM;
    try { const saved = Number(localStorage.getItem(zoomKey)); if (ZOOMS.includes(saved)) zoom = saved; } catch {}
    const smaller = element("button", { type: "button", class: "zoom-step", title: "Smaller text", "aria-label": "Smaller text", onclick: () => setZoom(ZOOMS[ZOOMS.indexOf(zoom) - 1]) }, "A−");
    const zoomLabel = element("button", { type: "button", class: "zoom-value", title: "Reset the size of the text", onclick: () => setZoom(DEFAULT_ZOOM) });
    const larger = element("button", { type: "button", class: "zoom-step", title: "Larger text", "aria-label": "Larger text", onclick: () => setZoom(ZOOMS[ZOOMS.indexOf(zoom) + 1]) }, "A+");
    const zoomBox = element("div", { class: "chat-zoom", role: "group", "aria-label": "Size of the text" }, smaller, zoomLabel, larger);
    const settingsButton = element("button", { type: "button", class: "chat-settings", title: "Settings of the conversation", "aria-label": "Settings of the conversation", "aria-expanded": "false",
      onclick: () => settingsButton.setAttribute("aria-expanded", String(root.classList.toggle("controls-open"))) }, svg("sliders"));
    const root = element(
      "div",
      { class: "chat chat-acp", hidden: true },
      element("div", { class: "chat-badge" },
        // The tabs, when they are folded, come back from here: the bar is just below them.
        element("button", { type: "button", class: "chat-tabs-show", title: "Show the tabs", "aria-label": "Show the tabs", onclick: () => document.getElementById("tabs-fold")?.click() },
          element("span", { class: "ci", html: '<svg viewBox="0 0 24 24"><path d="M6 9l6 6 6-6"/></svg>' })),
        cwd ? element("span", { class: "chat-cwd", title: cwdTitle }, svg("folder"), shortPath(cwd)) : null,
        element("span", { class: "chat-fill" }),
        // On a narrow screen these are behind the button: the conversation needs the room.
        settingsButton,
        element("div", { class: "chat-controls" }, optionBar, zoomBox, modeSelect)),
      feed,
      drawerAnchor,
      tray,
      status,
      signIn,
      menuBox,
      composer,
      fileInput,
    );
    container.append(root);
    function setZoom(value, { initial = false } = {}) {
      if (!ZOOMS.includes(value)) return;
      zoom = value;
      try { localStorage.setItem(zoomKey, String(value)); } catch {}
      root.style.setProperty("--chat-zoom", String(value));
      zoomLabel.textContent = `${Math.round(value * 100)}%`;
      smaller.disabled = value === ZOOMS[0];
      larger.disabled = value === ZOOMS.at(-1);
      // The text is bigger or smaller: stay at the end of the conversation if we were.
      // The box of the message follows the size of its text.
      requestAnimationFrame(() => grow());
      if (!initial && following) feed.scrollTop = feed.scrollHeight;
    }
    setZoom(zoom, { initial: true });

    function show() {
      visible = true;
      root.hidden = false;
      connect();
      input.focus();
    }

    // ------------------------------------------------------- connection
    function connect() {
      if (ws || !visible) return;
      const socket = mux.channel("chat", { id });
      ws = socket;
      socket.onopen = () => { if (ws !== socket) return; retry = 0; conversation.connected = true; renderStatus(); };
      socket.onmessage = (event) => {
        if (ws !== socket) return;
        try { handle(event.json); } catch (e) { console.error("chat message", e); }
      };
      socket.onclose = () => {
        if (ws !== socket) return;
        ws = null;
        conversation.connected = false;
        renderStatus();
        if (visible) retryTimer = setTimeout(connect, Math.min(1000 * 2 ** retry++, 10000));
      };
    }
    function disconnect() {
      clearTimeout(retryTimer);
      const socket = ws;
      ws = null;
      socket?.close();
      conversation.connected = false;
      conversation.menu = null;
      renderMenu();
    }
    const send = (message) => {
      if (ws?.readyState !== mux.OPEN) {
        toast("Not connected. Try again when the chat reconnects.", "error");
        return false;
      }
      ws.send(JSON.stringify(message));
      return true;
    };

    function handle(message) {
      switch (message.t) {
        case "state":
          Object.assign(conversation, { turns: message.turns, draft: message.draft || [], working: message.working, model: message.model, notice: message.notice, agents: message.agents || {} });
          Object.assign(conversation, { ready: !!message.ready, usage: message.usage || null, commands: message.commands || [], auth: message.auth || null, menu: message.menu || null, modes: message.modes || null, options: message.options || [], terminals: message.terminals || [] });
          renderFeed();
          renderMenu(); renderStatus(); renderModes(); renderOptions(); renderAuth();
          break;
        case "turns":
          conversation.turns = message.turns;
          conversation.draft = [];
          conversation.notice = null;
          renderFeed();
          break;
        case "agent":
          conversation.agents[message.id] = { turns: message.turns, draft: message.draft || [], working: message.working, agent_id: message.agent_id, title: message.title, background: message.background, cancelable: message.cancelable };
          renderFeed();
          break;
        case "agent_draft":
          if (conversation.agents[message.id]) conversation.agents[message.id].draft = message.parts;
          renderFeed();
          break;
        case "draft":
          conversation.draft = message.parts;
          renderFeed();
          break;
        case "working":
          conversation.working = message.value;
          renderStatus();
          renderPanel();
          renderOptions();
          break;
        case "ready":
          conversation.ready = message.value;
          // The empty conversation says whether the agent is starting.
          if (!conversation.turns.length && !conversation.draft.length) renderFeed();
          renderStatus();
          break;
        case "modes":
          conversation.modes = message.modes;
          renderModes();
          break;
        case "options":
          conversation.options = message.options;
          renderOptions();
          break;
        case "terminals":
          conversation.terminals = message.terminals;
          renderFeed();
          break;
        case "auth":
          conversation.auth = message.auth || null;
          renderAuth();
          break;
        case "commands":
          conversation.commands = message.commands || [];
          renderSlash();
          break;
        case "usage":
          conversation.usage = message.usage;
          renderStatus();
          break;
        case "model":
          conversation.model = message.name;
          renderStatus();
          break;
        case "notice":
          conversation.notice = message.text;
          if (!conversation.turns.length && !conversation.draft.length) renderFeed();
          renderStatus();
          break;
        case "menu":
          conversation.menu = message.menu;
          renderMenu();
          renderFeed();
          break;
      }
    }

    // ---------------------------------------------------------- markdown
    function inline(parent, text) {
      const token = /(`[^`\n]+`)|(\*\*[^*\n]+\*\*)|(__[^_\n]+__)|(\[[^\]\n]+\]\(https?:\/\/[^)\s]+\))|(\*[^*\s][^*\n]*\*)|(\bhttps?:\/\/[^\s<>)\]]+)/g;
      let last = 0;
      for (const match of text.matchAll(token)) {
        if (match.index > last) parent.append(text.slice(last, match.index));
        const [all] = match;
        if (match[1]) parent.append(element("code", {}, all.slice(1, -1)));
        else if (match[2] || match[3]) parent.append(element("strong", {}, all.slice(2, -2)));
        else if (match[4]) {
          const split = all.indexOf("](");
          parent.append(element("a", { href: all.slice(split + 2, -1), target: "_blank", rel: "noopener noreferrer" }, all.slice(1, split)));
        } else if (match[5]) parent.append(element("em", {}, all.slice(1, -1)));
        else parent.append(element("a", { href: all, target: "_blank", rel: "noopener noreferrer" }, all));
        last = match.index + all.length;
      }
      if (last < text.length) parent.append(text.slice(last));
      return parent;
    }

    function markdown(text) {
      const out = element("div", { class: "md" });
      const lines = text.replace(/\r\n?/g, "\n").split("\n");
      let i = 0;
      const isTableRow = (line) => /^\s*\|.*\|\s*$/.test(line);
      const cells = (line) => line.trim().replace(/^\||\|$/g, "").split("|").map((cell) => cell.trim());
      while (i < lines.length) {
        const line = lines[i];
        const fence = /^\s*(```|~~~)\s*([\w+-]*)/.exec(line);
        if (fence) {
          const code = [];
          i++;
          while (i < lines.length && !lines[i].trim().startsWith(fence[1])) code.push(lines[i++]);
          i++;
          out.append(element("pre", { class: "code" }, element("code", {}, code.join("\n"))));
          continue;
        }
        const heading = /^(#{1,6})\s+(.*)$/.exec(line);
        if (heading) {
          out.append(inline(element(`h${Math.min(heading[1].length + 1, 6)}`), heading[2]));
          i++;
          continue;
        }
        if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(line)) { out.append(element("hr")); i++; continue; }
        if (isTableRow(line) && i + 1 < lines.length && /^\s*\|?\s*:?-{2,}/.test(lines[i + 1])) {
          const head = cells(line);
          i += 2;
          const body = [];
          while (i < lines.length && isTableRow(lines[i])) body.push(cells(lines[i++]));
          out.append(element("div", { class: "table-wrap" }, element("table", {},
            element("thead", {}, element("tr", {}, head.map((cell) => inline(element("th"), cell)))),
            element("tbody", {}, body.map((row) => element("tr", {}, row.map((cell) => inline(element("td"), cell))))))));
          continue;
        }
        if (/^\s*>/.test(line)) {
          const quote = [];
          while (i < lines.length && /^\s*>/.test(lines[i])) quote.push(lines[i++].replace(/^\s*>\s?/, ""));
          const box = element("blockquote");
          box.append(markdown(quote.join("\n")));
          out.append(box);
          continue;
        }
        const item = /^(\s*)([-*+]|\d+[.)])\s+(.*)$/.exec(line);
        if (item) {
          const ordered = /\d/.test(item[2]);
          const list = element(ordered ? "ol" : "ul");
          const base = item[1].length;
          while (i < lines.length) {
            const next = /^(\s*)([-*+]|\d+[.)])\s+(.*)$/.exec(lines[i]);
            if (!next || next[1].length < base) break;
            if (next[1].length > base) {
              // One level of nesting: attach to the previous item.
              const nested = [];
              while (i < lines.length && /^(\s*)([-*+]|\d+[.)])\s+/.test(lines[i]) && /^\s*/.exec(lines[i])[0].length > base) nested.push(lines[i++].slice(base + 2));
              const holder = list.lastElementChild;
              if (holder) holder.append(markdown(nested.join("\n")));
              continue;
            }
            list.append(inline(element("li"), next[3]));
            i++;
          }
          out.append(list);
          continue;
        }
        if (!line.trim()) { i++; continue; }
        const paragraph = [];
        while (i < lines.length && lines[i].trim() && !/^\s*(```|~~~|#{1,6}\s|>|([-*+]|\d+[.)])\s)/.test(lines[i]) && !isTableRow(lines[i])) paragraph.push(lines[i++]);
        if (!paragraph.length) { paragraph.push(lines[i++]); }
        const p = element("p");
        paragraph.forEach((text, index) => { if (index) p.append(element("br")); inline(p, text); });
        out.append(p);
      }
      return out;
    }

    // ----------------------------------------------------------- parts
    const mediaUrl = (image) => `/api/terminals/${id}/media/${image.id}`;
    // Whether the feed follows new content. Pictures change the height when
    // they load, after the feed was scrolled.
    let following = true;
    function picture(image) {
      const img = element("img", { src: mediaUrl(image), alt: "Picture", loading: "lazy" });
      img.addEventListener("load", () => { if (following) feed.scrollTop = feed.scrollHeight; });
      return element("a", { class: "chat-img", href: mediaUrl(image), target: "_blank", rel: "noopener" }, img);
    }

    const clip = (text) => (text.length > MAX_OUTPUT ? `${text.slice(0, MAX_OUTPUT)}\n… (${text.length - MAX_OUTPUT} more characters)` : text);

    function toolLabel(tool) {
      const verbs = KIND_VERB[tool.kind];
      const done = !!tool.output;
      const verb = verbs ? verbs[done ? 1 : 0] : done ? tool.name : `Using ${tool.name}`;
      return element("span", { class: "step-label" }, element("b", {}, verb), tool.summary ? ` ${tool.summary}` : "");
    }

    function diffLines(label, text, cls) {
      return element("pre", { class: `diff ${cls}` }, ...text.split("\n").slice(0, 80).map((line) => element("span", {}, `${label} ${line}\n`)));
    }

    /** The helper agent a tool call started. The result of the call names it
     *  (`agentId: …`); until the result comes, its first message is the call's
     *  prompt. */
    function agentOf(tool) {
      if (tool.kind !== "agent") return null;
      // An ACP agent names the helper by the call that started it.
      if (conversation.agents[tool.id]) return { id: tool.id, agent: conversation.agents[tool.id] };
      const named = /agentId:\s*([0-9a-f]+)/i.exec(tool.output?.text || "");
      if (named && conversation.agents[named[1]]) return { id: named[1], agent: conversation.agents[named[1]] };
      const prompt = String(tool.input?.prompt || "").trim().slice(0, 80);
      if (!prompt) return null;
      for (const [id, agent] of Object.entries(conversation.agents)) {
        const first = agent.turns[0]?.parts.map((part) => part.text || "").join("\n") || "";
        if (first.includes(prompt)) return { id, agent };
      }
      return null;
    }
    /** A tool is running until it has a result, and a helper agent for as long as it works. */
    const isRunning = (tool) => !tool.output || !!agentOf(tool)?.agent.working;

    // ------------------------------------------------- background work
    // The helpers of the session, and the commands the agent listed as going on
    // in the background. The daemon's log keeps them after they end, so the list
    // comes back with the page. What the person removes is remembered by the browser.
    const dismissedKey = `codeenv.chat.dismissed:${id}`;
    const dismissed = new Set();
    try { for (const key of JSON.parse(localStorage.getItem(dismissedKey) || "[]")) dismissed.add(key); } catch {}
    const rememberDismissed = () => { try { localStorage.setItem(dismissedKey, JSON.stringify([...dismissed].slice(-200))); } catch {} };
    let view = null;         // the key of the task whose detail the drawer shows
    let viewFrom = "list";   // where it was opened from: "list" has a way back, a bar has not
    let drawerOpen = false;
    let drawerKind = "agent"; // which list the drawer shows
    let shownKey = null;
    // How many that ended a list keeps, after those that work.
    const KEPT = { agent: 20, terminal: 10 };
    const LABEL = { agent: "Helper agents", terminal: "Commands" };

    function currentTasks() {
      // Only an agent session lists its work. Every helper counts, whether the
      // agent says it works in the background (Claude) or not (Codex starts its
      // helpers without saying so).
      const found = [];
      for (const [agentId, agent] of Object.entries(conversation.agents)) {
        found.push({ key: `agent:${agentId}`, kind: "agent", id: agentId, title: agent.title || "Sub-agent", running: !!agent.working, cancelable: !!agent.working && !!agent.cancelable });
      }
      for (const command of conversation.terminals || []) {
        found.push({ key: `terminal:${command.id}`, kind: "terminal", id: command.id, title: (command.command || "A command").split("\n")[0], running: !!command.running, cancelable: !!command.running && !!command.cancelable, command });
      }
      return found.filter((task) => !dismissed.has(task.key));
    }

    // Opening a list again closes it; another one replaces it.
    const toggleKind = (kind) => {
      if (drawerOpen && drawerKind === kind && !view) drawerOpen = false;
      else { drawerOpen = true; drawerKind = kind; view = null; }
      renderPanel();
    };
    const openTask = (key, from = "list") => { view = key; viewFrom = from; drawerKind = key.split(":")[0]; drawerOpen = true; renderPanel(); };
    const backToList = () => { view = null; renderPanel(); };
    const closeDrawer = () => { drawerOpen = false; view = null; renderPanel(); };
    function dismiss(keys) {
      for (const key of keys) { dismissed.add(key); if (view === key) view = null; }
      rememberDismissed();
      renderPanel();
    }

    const stopMessage = (task) => ({ t: task.kind === "agent" ? "cancel_agent" : "cancel_terminal", id: task.id });
    const stopTaskButton = (task) => element("button", { type: "button", class: "agent-stop", title: task.kind === "agent" ? "Stop this agent" : "Stop this command", onclick: (event) => { event.stopPropagation(); send(stopMessage(task)); } }, svg("stop"), "Stop");

    function taskRow(task) {
      const label = task.kind === "agent" ? "Open this helper agent" : "Open this command";
      const act = task.running ? (task.cancelable ? stopTaskButton(task) : null)
        : element("button", { type: "button", class: "task-dismiss", title: "Remove from the list", "aria-label": "Remove from the list", onclick: (event) => { event.stopPropagation(); dismiss([task.key]); } }, svg("x"));
      return element("div", { class: `agent-row task-row kind-${task.kind}${task.running ? "" : " done"}${act ? " has-act" : ""}`, role: "button", tabindex: "0", title: label, "aria-label": `${label}: ${task.title}`,
        onclick: () => openTask(task.key),
        onkeydown: (event) => { if (event.target === event.currentTarget && (event.key === "Enter" || event.key === " ")) { event.preventDefault(); openTask(task.key); } } },
        svg(task.kind === "agent" ? "agent" : "shell"),
        element("span", { class: `task-title${task.kind === "terminal" ? " agent-command" : ""}`, title: task.title }, task.title),
        element("span", { class: `task-state${task.running ? "" : " ok"}` }, task.running ? live(task.kind) : svg("check")),
        act);
    }

    const closeButton = () => element("button", { type: "button", class: "drawer-close", title: "Close (Esc)", "aria-label": "Close", onclick: closeDrawer }, svg("x"));

    /** What works first, then the latest that ended. */
    const ordered = (tasks, kind) => [...tasks.filter((task) => task.running), ...tasks.filter((task) => !task.running).reverse().slice(0, KEPT[kind])];

    // The page redraws on every update, and a button pressed while its element is
    // replaced loses the click. So the bar and the drawer are only rebuilt when
    // what they show has changed.
    let barSignature = "";
    let listSignature = "";
    let headSignature = "";
    let bodySignature = "";
    let buttonsSignature = "";
    // A command that goes on is a state, not an activity: a still dot. Only a
    // helper that works turns.
    const live = (kind) => kind === "agent" ? spinner() : element("span", { class: "live-dot", title: "Running" });

    function renderPanel() {
      const all = currentTasks();
      if (view && !all.some((task) => task.key === view)) view = null;
      drawer.hidden = !drawerOpen;
      drawer.classList.toggle("detail", !!view);

      // The buttons by the cost: one list each; a dot says something works.
      const buttons = JSON.stringify(["agent", "terminal"].map((kind) => [all.some((task) => task.kind === kind), all.some((task) => task.kind === kind && task.running)]).concat([drawerOpen, drawerKind]));
      if (buttons !== buttonsSignature) {
        buttonsSignature = buttons;
        for (const button of [historyButton, commandsButton]) {
          const kind = button.dataset.kind;
          const ofKind = all.filter((task) => task.kind === kind);
          // Always there, empty or not.
          button.hidden = false;
          button.replaceChildren(svg(kind === "agent" ? "agent" : "terminal"), ...(ofKind.some((task) => task.running) ? [element("span", { class: "tb-dot" })] : []));
          const on = drawerOpen && drawerKind === kind;
          button.classList.toggle("on", on);
          button.setAttribute("aria-expanded", String(on));
        }
      }

      // The bars: one for each helper that works. A helper that ended keeps its bar
      // only while its window is open; it goes when the window is closed.
      const working = all.filter((task) => task.kind === "agent" && task.running);
      const viewed = drawerOpen && view?.startsWith("agent:") ? all.find((task) => task.key === view && !task.running) : null;
      const chips = viewed ? [...working, viewed] : working;
      const shown = chips.slice(0, 4);
      const opened = (task) => drawerOpen && view === task.key && viewFrom === "bar";
      const barNow = JSON.stringify([shown.map((task) => [task.key, task.title, task.running, opened(task)]), chips.length - shown.length]);
      taskBar.hidden = !chips.length;
      if (barNow !== barSignature) {
        barSignature = barNow;
        taskBar.replaceChildren(...shown.map((task) => element("button", { type: "button", class: `tb-chip kind-agent${task.running ? "" : " done"}${opened(task) ? " on" : ""}`, title: task.title, "aria-expanded": String(opened(task)),
          // A second click on the bar closes its window.
          onclick: () => (opened(task) ? closeDrawer() : openTask(task.key, "bar")) },
          task.running ? spinner() : svg("check"), element("span", { class: "t" }, task.title))),
          ...(chips.length > shown.length ? [element("button", { type: "button", class: "tb-chip more", onclick: () => toggleKind("agent") }, `+${chips.length - shown.length}`)] : []));
      }

      if (!drawerOpen) {
        if (drawer.firstChild) drawer.replaceChildren();
        listSignature = headSignature = bodySignature = "";
        shownKey = null;
        return;
      }
      if (view) renderDetail(all);
      else {
        shownKey = null;
        headSignature = bodySignature = "";
        const tasks = ordered(all.filter((task) => task.kind === drawerKind), drawerKind);
        const listing = JSON.stringify([drawerKind, tasks.map((task) => [task.key, task.title, task.running, task.cancelable])]);
        if (listing === listSignature && drawer.querySelector(".drawer-cols")) return;
        listSignature = listing;
        const working = tasks.filter((task) => task.running).length;
        drawer.replaceChildren(element("div", { class: "drawer-cols" },
          element("div", { class: "drawer-col", "data-kind": drawerKind },
            element("div", { class: `side-label kind-${drawerKind}` }, svg(drawerKind === "agent" ? "agent" : "shell"), LABEL[drawerKind], element("span", { class: "count" }, working ? `${working} working` : "none working"),
              // Removes what ended from this list; what works stays.
              tasks.some((task) => !task.running) ? element("button", { type: "button", class: "side-clear", title: "Remove what ended from this list", onclick: () => dismiss(currentTasks().filter((task) => task.kind === drawerKind && !task.running).map((task) => task.key)) }, "Clear") : null,
              closeButton()),
            ...(tasks.length ? tasks.map(taskRow) : [element("p", { class: "drawer-empty muted" }, drawerKind === "agent" ? "No helper agent yet." : "No command in the background yet.")]))));
      }
    }

    function renderDetail(all) {
      const task = all.find((entry) => entry.key === view);
      listSignature = "";
      const head = drawer.querySelector(".detail-head");
      const old = drawer.querySelector(".detail-body");
      const fresh = shownKey !== view || !head || !old;
      const headNow = JSON.stringify([task.key, task.title, task.running, task.cancelable, viewFrom]);
      const agent = task.kind === "agent" ? conversation.agents[task.id] : null;
      const bodyNow = task.kind === "agent" ? JSON.stringify(agent || null) : String(task.command?.output || "");
      const newHead = () => element("div", { class: "detail-head" },
        // Opened from a bar, there is no list behind it: only the cross.
        viewFrom === "list" ? element("button", { type: "button", class: "detail-back", onclick: backToList, title: "Back to the list (Esc)" }, svg("chev"), "Back") : null,
        element("span", { class: `detail-kind kind-${task.kind}` }, svg(task.kind === "agent" ? "agent" : "shell")),
        element("b", { class: `detail-title${task.kind === "terminal" ? " agent-command" : ""}`, title: task.title }, task.title),
        element("span", { class: "muted detail-state" }, task.running ? "Working…" : "Finished"),
        task.running && task.cancelable ? stopTaskButton(task) : null,
        closeButton());
      const newBody = () => {
        let content;
        if (task.kind === "agent") content = agent ? agentBody({ summary: task.title }, { id: task.id, agent }) : element("p", { class: "muted" }, "This agent is no longer available.");
        else content = element("div", { class: "agent" }, element("pre", { class: "code out" }, element("code", {}, clip(task.command?.output || "No output yet."))));
        return element("div", { class: "detail-body" }, element("div", { class: "detail-column" }, content));
      };
      if (fresh) {
        const body = newBody();
        drawer.replaceChildren(newHead(), body);
        body.scrollTop = body.scrollHeight;
      } else {
        // The head stays while it says the same; the body is redrawn when its content moved.
        if (headNow !== headSignature) head.replaceWith(newHead());
        if (bodyNow !== bodySignature) {
          const nearBottom = old.scrollHeight - old.scrollTop - old.clientHeight < 80;
          const restore = preserveControls(drawer);
          const body = newBody();
          old.replaceWith(body);
          restore();
          if (nearBottom) body.scrollTop = body.scrollHeight;
        }
      }
      headSignature = headNow;
      bodySignature = bodyNow;
      shownKey = view;
    }

    // Escape goes back, then closes. The focus may be on the page itself (the
    // row that was clicked is gone), so the key is read on the document, for the
    // chat in view.
    const onEscape = (event) => {
      if (event.key !== "Escape" || event.defaultPrevented || !visible || !root.offsetParent) return;
      // The message box is part of the chat: Escape there goes back too (it stops
      // the agent first, when it works).
      if (event.target.closest?.("input, select, textarea:not(.chat-input)") || document.querySelector("dialog[open]")) return;
      if (view && viewFrom === "list") { event.preventDefault(); backToList(); }
      else if (drawerOpen) { event.preventDefault(); closeDrawer(); }
    };
    document.addEventListener("keydown", onEscape);
    // A tap on the conversation closes the drawer.
    feed.addEventListener("click", () => { if (drawerOpen) closeDrawer(); });

    /** Whether the list under the conversation shows this call. */
    function inBackgroundList(tool) {
      if ((conversation.terminals || []).some((command) => command.listed && command.tool === tool.id)) return true;
      const helper = agentOf(tool)?.agent;
      return !!helper && helper.working && !!helper.background;
    }

    function agentBody(tool, { id, agent }) {
      const box = element("div", { class: "agent" });
      // The first message is the prompt, which the call already shows.
      const turns = agent.turns.slice(1);
      const nodes = turns.flatMap((turn) => partsView(turn.parts.filter((part) => part.type !== "image"), { live: false }));
      if (agent.draft.length) nodes.push(...partsView(agent.draft, { live: true }));
      box.append(...nodes);
      // The protocol has no way to write to a helper.
      if (agent.working) box.append(element("div", { class: "agent-working muted" }, spinner(), "Working…"));
      return box;
    }

    function toolDetail(tool) {
      const box = element("div", { class: "step-detail" });
      const input = tool.input || {};
      if (tool.kind === "shell" && input.command) box.append(element("pre", { class: "code" }, element("code", {}, `$ ${input.command}`)));
      else if (tool.kind === "edit") {
        const edits = Array.isArray(input.edits) ? input.edits : [input];
        for (const edit of edits) {
          if (edit.old_string != null) box.append(diffLines("-", String(edit.old_string), "del"));
          if (edit.new_string != null) box.append(diffLines("+", String(edit.new_string), "add"));
        }
      } else if (tool.kind === "write" && typeof input.content === "string") box.append(diffLines("+", input.content, "add"));
      else if (tool.kind === "plan" && input.plan) box.append(markdown(String(input.plan)));
      else if (tool.kind === "todo" && Array.isArray(input.todos)) box.append(todoList(input.todos));
      else if (tool.kind === "agent" && input.prompt) box.append(element("details", { class: "agent-prompt" }, element("summary", {}, "Instructions"), markdown(String(input.prompt))));
      else if (!tool.output && tool.kind !== "read") box.append(element("pre", { class: "code" }, element("code", {}, clip(JSON.stringify(input, null, 2)))));
      const helper = agentOf(tool);
      if (helper) box.append(agentBody(tool, helper));
      if (tool.output) {
        for (const image of tool.output.images || []) box.append(picture(image));
        if (tool.output.text && tool.kind !== "plan") box.append(element("pre", { class: `code out${tool.output.error ? " error" : ""}` }, element("code", {}, clip(tool.output.text))));
      }
      return box;
    }

    function todoList(todos) {
      return element("ul", { class: "todos" }, todos.map((todo) =>
        element("li", { class: todo.status || "" }, element("span", { class: "box" }, todo.status === "completed" ? "✓" : todo.status === "in_progress" ? "…" : ""), todo.content || todo.activeForm || "")));
    }

    function step(tool) {
      const running = isRunning(tool);
      // A helper is known to work in the background only once its call returns:
      // the step was open until then, and a new key forgets that.
      const background = !!agentOf(tool)?.agent.background;
      const failed = tool.output?.error;
      const hasDetail = !!(tool.output?.text || tool.output?.images?.length || ["shell", "edit", "write", "plan", "todo", "agent"].includes(tool.kind) || running);
      const row = element(
        "details",
        { "data-chat-key": `tool:${tool.id}${background ? ":bg" : ""}`, class: `step${running ? " running" : ""}${failed ? " failed" : ""}`, open: tool.kind === "plan" || tool.kind === "todo" || (tool.kind === "agent" && running && !agentOf(tool)?.agent.background) || undefined },
        element("summary", {},
          running ? spinner() : svg(failed ? "x" : KIND_ICON[tool.kind] || "tool"),
          toolLabel(tool), hasDetail ? svg("chev") : null),
      );
      if (hasDetail) row.append(toolDetail(tool));
      return row;
    }

    /** Consecutive tool calls fold into one line once they are done. */
    function steps(tools, { live }) {
      if (tools.length === 1 || tools.some((tool) => tool.kind === "plan" || tool.kind === "todo")) return element("div", { class: "steps" }, tools.map(step));
      const running = tools.some(isRunning);
      const counts = new Map();
      for (const tool of tools) {
        const verb = (KIND_VERB[tool.kind] || [0, tool.name])[1];
        counts.set(verb, (counts.get(verb) || 0) + 1);
      }
      const summary = [...counts].map(([verb, count]) => `${verb} ×${count}`).join(" · ");
      return element("details", { class: "steps group", open: running || live || undefined },
        element("summary", {}, running ? spinner() : svg("check"), element("span", { class: "step-label" }, running ? `${tools.length} steps, working…` : `${tools.length} steps`, element("span", { class: "muted" }, ` ${summary}`)), svg("chev")),
        element("div", { class: "group-body" }, tools.map(step)));
    }

    // ------------------------------------------------------- questions
    const normalize = (text) => (text || "").toLowerCase().replace(/[^\p{L}\p{N}]+/gu, " ").trim();

    /** Where a question's option is in the terminal's menu. The menu shows the
     *  label on one row and may put a description or the end of the label under
     *  it, so the label alone can be shorter than the agent's. */
    function placeOf(menu, option) {
      const wanted = normalize(option.label);
      const exact = menu.options.findIndex((entry) => normalize(entry.label) === wanted || normalize(`${entry.label} ${entry.detail || ""}`) === wanted);
      if (exact >= 0) return exact;
      let best = -1, length = 2;
      menu.options.forEach((entry, index) => {
        const shown = normalize(entry.label);
        if (shown.length > length && wanted.startsWith(shown)) { best = index; length = shown.length; }
      });
      return best;
    }

    /** The question the terminal is showing now, among those the agent asked. */
    function activeItem(question) {
      const menu = conversation.menu;
      if (!menu || question.answer != null) return null;
      // The menu belongs to a question when it offers that question's options.
      // The question's words alone do not tell: the review that follows the
      // questions repeats them.
      const offered = question.items.filter((item) => item.options.some((option) => placeOf(menu, option) >= 0));
      if (offered.length <= 1) return offered[0] || null;
      const screen = normalize([menu.title, menu.body, menu.question].join(" "));
      return offered.find((item) => screen.includes(normalize(item.question))) || offered[0];
    }

    /** Claude Code answers with a sentence around "question"="answer" pairs. */
    function answerText(answer) {
      const pairs = [...answer.matchAll(/"([^"]*)"="([^"]*)"/g)];
      return pairs.length ? pairs.map((pair) => pair[2]).join(", ") : answer;
    }

    /** Options of the terminal's menu where the person writes instead of picks. */
    const FREE_TEXT = /^(type something|tell claude|other)/i;
    function freeText(index, placeholder) {
      const field = element("input", { "data-chat-key": `answer:${conversation.menu?.title}:${conversation.menu?.question}:${index}`, type: "text", placeholder, "aria-label": placeholder });
      return element("form", { class: "ask-other", onsubmit: (event) => {
        event.preventDefault();
        if (field.value.trim()) send({ t: "other", index, text: field.value.trim() });
      } }, field, element("button", { type: "submit" }, "Send"));
    }

    function questionCard(question) {
      const card = element("div", { class: "ask" });
      const item = activeItem(question);
      for (const each of question.items) {
        const interactive = item === each;
        const block = element("div", { class: `ask-item${interactive ? " live" : ""}` },
          element("div", { class: "ask-head" }, svg("ask"), each.header || "Question"),
          element("div", { class: "ask-q" }, each.question));
        const options = element("div", { class: "ask-options" });
        const menu = conversation.menu;
        each.options.forEach((option) => {
          const place = interactive ? placeOf(menu, option) : -1;
          const ticked = place >= 0 && menu.options[place].checked;
          const choice = element("button", { type: "button", class: `ask-option${ticked ? " ticked" : ""}`, role: menu?.multiple ? "checkbox" : null, "aria-checked": interactive && menu?.multiple ? String(!!ticked) : null, disabled: place < 0 || undefined, title: place < 0 && interactive ? "Not found in the terminal's menu: answer there" : null, onclick: () => { send({ t: "choose", index: place }); } },
            menu?.multiple && interactive ? element("span", { class: "tick" }, ticked ? "✓" : "") : null,
            element("span", { class: "ask-text" }, element("b", {}, option.label), option.description ? element("span", {}, option.description) : null,
              option.preview ? element("pre", { class: "ask-preview" }, option.preview) : null));
          options.append(choice);
        });
        if (interactive && menu.multiple) {
          options.append(element("button", { type: "button", class: "ask-submit", onclick: () => send({ t: "submit" }) }, "Submit"));
        } else if (interactive) {
          const other = menu.options.findIndex((entry) => FREE_TEXT.test(entry.label));
          if (other >= 0) options.append(freeText(other, "Another answer…"));
        }
        block.append(options);
        card.append(block);
      }
      if (question.answer != null) card.append(element("div", { class: "ask-answer" }, svg("check"), answerText(question.answer)));
      else if (!item) card.append(element("div", { class: "ask-wait muted" }, "Waiting for the question…"));
      return card;
    }

    /** A slash command, a compaction, an interruption: a line like a tool's. */
    function eventRow(event) {
      const icon = { command: "shell", compaction: "list", interrupted: "stop" }[event.kind] || "tool";
      const row = element("details", { class: `step event-row ${event.kind}` },
        element("summary", {}, svg(icon), element("span", { class: "step-label" }, element("b", {}, event.kind === "command" ? "Ran" : ""), event.kind === "command" ? ` ${event.title}` : event.title), event.detail ? svg("chev") : null));
      if (event.detail) row.append(element("div", { class: "step-detail" }, event.kind === "compaction" ? markdown(event.detail) : element("pre", { class: "code out" }, element("code", {}, clip(event.detail)))));
      return row;
    }

    // ------------------------------------------------------------ feed
    function partsView(parts, { live }) {
      const nodes = [];
      let tools = [];
      const flush = () => { if (tools.length) nodes.push(steps(tools, { live })); tools = []; };
      for (const part of parts) {
        // A helper working in the background is in the list under the
        // conversation, not in the text. Its call comes back here with its
        // report once it is done.
        if (part.type === "tool" && inBackgroundList(part)) continue;
        if (part.type === "tool") { tools.push(part); continue; }
        flush();
        if (part.type === "text") nodes.push(markdown(part.text));
        else if (part.type === "thinking") nodes.push(element("details", { class: "thinking" }, element("summary", {}, svg("think"), "Thinking", svg("chev")), element("div", { class: "thinking-body" }, markdown(part.text))));
        else if (part.type === "image") nodes.push(picture(part.image));
        else if (part.type === "question") nodes.push(questionCard(part));
        else if (part.type === "event") nodes.push(eventRow(part));
      }
      flush();
      return nodes;
    }

    // A file attached from here is typed into the terminal as its path, and
    // comes back inside the message. The path is replaced by a chip (or, for
    // a picture that is shown, removed).
    const ATTACHED = /\S*\/uploads\/[0-9a-f]+\/[0-9a-f]{8}-(\S+)/g;
    const IMAGE_FILE = /\.(?:png|jpe?g|gif|webp)$/i;

    function turnView(turn, { live = false } = {}) {
      let parts = turn.parts;
      const files = [];
      if (turn.role === "user") {
        const hasImage = parts.some((part) => part.type === "image");
        parts = parts
          .map((part) => {
            if (part.type !== "text") return part;
            const text = part.text.replace(ATTACHED, (_all, name) => {
              if (!(hasImage && IMAGE_FILE.test(name))) files.push(name);
              return "";
            });
            // What "Message this agent" typed for the main agent to pass on.
            const relayed = /^Use SendMessage to pass this message to the sub-agent "([^"]*)" \(id [0-9a-f]+\), word for word: ([\s\S]*)$/.exec(text.trim());
            return { ...part, text: relayed ? `To ${relayed[1] || "the sub-agent"}: ${relayed[2]}` : text.trim() };
          })
          .filter((part) => part.type !== "text" || part.text);
      }
      const nodes = partsView(parts, { live });
      if (files.length) nodes.push(element("div", { class: "chat-files" }, files.map((name) => element("span", { class: "chip" }, svg("read"), name))));
      // What only happened in the session is not something the person said.
      const happened = parts.length > 0 && parts.every((part) => part.type === "event");
      return element("div", { class: `turn ${happened ? "event" : turn.role}` }, element("div", { class: "turn-body" }, nodes));
    }

    /** A message the API merged from several (a command, then what the person
     *  wrote) shows as separate things: events apart from the words. */
    function turnViews(turn, options) {
      const runs = [];
      for (const part of turn.parts) {
        const event = part.type === "event";
        if (!runs.length || runs.at(-1).event !== event) runs.push({ event, parts: [] });
        runs.at(-1).parts.push(part);
      }
      return runs.map((run) => turnView({ ...turn, parts: run.parts }, options));
    }

    // Streaming updates rebuild the feed. Keep interactive state by identity,
    // so an update cannot erase a reply or close the tool being inspected.
    function preserveControls(parent) {
      const saved = new Map([...parent.querySelectorAll("[data-chat-key]")].map((node) =>
        [node.dataset.chatKey, { value: node.value, open: node.open, focused: node === document.activeElement, start: node.selectionStart, end: node.selectionEnd }]));
      return () => {
        for (const node of parent.querySelectorAll("[data-chat-key]")) {
          const state = saved.get(node.dataset.chatKey);
          if (!state) continue;
          if (state.value !== undefined) node.value = state.value;
          if (node.dataset.grow !== undefined) grow(node);
          if (state.open !== undefined) node.open = state.open;
          if (state.focused) {
            node.focus({ preventScroll: true });
            if (state.start != null) node.setSelectionRange(state.start, state.end);
          }
        }
      };
    }

    // The feed is redrawn on every update, and a button pressed while its element
    // is replaced loses the click. A turn that has not changed keeps its elements,
    // and an element that is already in place is not moved.
    const turnCache = new Map();
    function cachedTurnViews(turn, index) {
      const hasAgent = turn.parts.some((part) => part.type === "tool" && part.kind === "agent");
      const hasQuestion = turn.parts.some((part) => part.type === "question");
      // What else a turn is drawn from: the helpers it shows, the commands that
      // hide their call, the form of a question.
      const signature = JSON.stringify(turn) + JSON.stringify((conversation.terminals || []).map((command) => [command.tool, command.listed]))
        + (hasAgent ? JSON.stringify(conversation.agents) : "") + (hasQuestion ? JSON.stringify(conversation.menu) : "");
      const hit = turnCache.get(index);
      if (hit?.signature === signature) return hit.nodes;
      const nodes = turnViews(turn);
      turnCache.set(index, { signature, nodes });
      return nodes;
    }

    function reconcile(parent, nodes) {
      const wanted = new Set(nodes);
      for (const child of [...parent.childNodes]) if (!wanted.has(child)) child.remove();
      nodes.forEach((node, index) => {
        const current = parent.childNodes[index];
        if (current !== node) parent.insertBefore(node, current || null);
      });
    }

    function renderFeed() {
      if (!visible) return;
      const nearBottom = feed.scrollHeight - feed.scrollTop - feed.clientHeight < 80;
      following = nearBottom;
      const nodes = conversation.turns.flatMap((turn, index) => cachedTurnViews(turn, index));
      if (conversation.draft.length) nodes.push(...turnViews({ role: "assistant", parts: conversation.draft }, { live: true }));
      if (!nodes.length) {
        // An agent that does not start says why here, where it is seen.
        if (conversation.notice) nodes.push(element("div", { class: "chat-empty error" }, svg("warn"), element("p", { class: "chat-empty-notice" }, conversation.notice)));
        else if (!conversation.ready) nodes.push(element("div", { class: "chat-empty" }, spinner(), element("p", {}, "Starting the agent…")));
        else nodes.push(element("div", { class: "chat-empty" }, svg("chat"), element("p", {}, "Write a message to start.")));
      } else if (!nodes.length) {
        nodes.push(element("div", { class: "chat-empty" }, svg("chat"),
          element("p", {}, "No conversation yet."),
          element("p", { class: "muted" }, "Start an agent in this terminal (for example claude) and write to it here. Agents started before the view was enabled are not connected to it.")));
      }
      const restore = preserveControls(feed);
      reconcile(feed, nodes);
      restore();
      if (nearBottom) feed.scrollTop = feed.scrollHeight;
      renderPanel();
      renderStatus();
    }

    function renderStatus() {
      stopButton.hidden = !conversation.working;
      const waiting = !!conversation.menu;
      status.className = `chat-status${conversation.notice ? " error" : ""}`;
      statusText.replaceChildren();
      if (conversation.notice) statusText.append(svg("warn"), conversation.notice);
      else if (!conversation.connected) statusText.append("Connecting…");
      else if (!conversation.ready) statusText.append(spinner(), "Starting the agent…");
      else if (waiting) statusText.append(svg("ask"), "Waiting for your answer");
      else if (conversation.working) statusText.append(spinner(), "Working…");
      else statusText.append(conversation.model ? `Ready · ${conversation.model}` : "Ready");
      const used = conversation.notice ? "" : usageText(conversation.usage);
      usageSpan.hidden = !used;
      if (usageSpan.textContent !== used) usageSpan.textContent = used;
    }

    /** A list for each setting the agent offers (the model, the effort): it
     *  applies from the next message, so it waits while the agent works. */
    function renderOptions() {
      if (!optionBar) return;
      const options = conversation.options || [];
      optionBar.hidden = !options.length;
      optionBar.replaceChildren(...options.map((option) => {
        const select = element("select", { class: "chat-session-option", "aria-label": option.name, title: option.name, disabled: conversation.working || undefined },
          ...option.choices.map((choice) => element("option", { value: choice.value, title: choice.description }, choice.name)));
        select.value = option.current;
        select.addEventListener("change", () => send({ t: "option", id: option.id, value: select.value }));
        return element("label", { class: "chat-option" }, element("span", {}, option.name), select);
      }));
    }

    function renderModes() {
      const modes = conversation.modes;
      if (!modeSelect) return;
      modeSelect.hidden = !modes || modes.available.length < 2;
      if (modeSelect.hidden) return;
      modeSelect.replaceChildren(...modes.available.map((mode) => element("option", { value: mode.id, title: mode.description }, mode.name)));
      modeSelect.value = modes.current;
      // The configuration keeps the session in its mode.
      modeSelect.disabled = !!modes.fixed;
      modeSelect.title = modes.fixed ? "The mode of this session is set by the configuration" : "How often the agent asks before it acts";
    }

    const compact = (count) => (count >= 1e6 ? `${(count / 1e6).toFixed(1)}M` : count >= 1e3 ? `${Math.round(count / 1e3)}k` : String(count));
    /** What the agent says about context and cost. */
    function usageText(usage) {
      if (!usage) return "";
      const parts = [];
      if (usage.used != null && usage.size) parts.push(`context ${compact(usage.used)} / ${compact(usage.size)}`);
      const last = usage.last;
      if (last) {
        // What the last answer used: everything it read, and what it wrote.
        const read = (last.inputTokens || 0) + (last.cachedReadTokens || 0) + (last.cachedWriteTokens || 0);
        if (read || last.outputTokens) parts.push(`last ↑${compact(read)} ↓${compact(last.outputTokens || 0)}`);
      }
      if (usage.cost?.amount != null) parts.push(`${usage.cost.currency === "USD" ? "$" : ""}${usage.cost.amount.toFixed(2)}${usage.cost.currency === "USD" ? "" : ` ${usage.cost.currency}`}`);
      return parts.join(" · ");
    }

    // ------------------------------------------------------------ menu
    function renderMenu() {
      const menu = conversation.menu;
      menuBox.hidden = !menu;
      const restore = preserveControls(menuBox);
      menuBox.replaceChildren();
      if (!menu) { renderStatus(); return; }
      // A question of the agent is answered in the conversation itself.
      const asked = pendingQuestion();
      if (asked && activeItem(asked)) { menuBox.hidden = true; renderStatus(); return; }
      // A row of tabs (several questions, then their review) is not a title.
      const tabs = /^[←→☐☒✔\s]/.test(menu.title);
      menuBox.append(element("div", { class: "menu-title" }, svg("warn"), tabs ? menu.question || "Your answer is needed" : menu.title || "Your answer is needed"));
      if (menu.body.trim()) menuBox.append(element("pre", { class: "code" }, element("code", {}, menu.body)));
      if (menu.question && !tabs) menuBox.append(element("div", { class: "menu-q" }, menu.question));
      const primary = menu.options.findIndex((option) => /^(yes|allow|approve|proceed|accept|continue|trust|submit)/i.test(option.label));
      const options = element("div", { class: "menu-options" });
      menu.options.forEach((option, index) => {
        if (FREE_TEXT.test(option.label)) { options.append(freeText(index, option.label)); return; }
        options.append(element("button", { type: "button", class: index === (primary < 0 ? menu.options.findIndex((o) => o.selected) : primary) ? "primary" : "", onclick: () => {
          // A page the agent asks for opens on this click, which the browser allows.
          if (menu.link && index === 0) window.open(menu.link, "_blank", "noopener,noreferrer");
          send({ t: "choose", index });
        } },
          option.number ? element("kbd", {}, option.number) : null, option.label.replace(/\s*\(esc\)\s*$/i, "")));
      });
      menuBox.append(options);
      restore();
      renderStatus();
    }

    function pendingQuestion() {
      const last = conversation.draft.length ? conversation.draft : conversation.turns.at(-1)?.parts || [];
      for (let index = last.length - 1; index >= 0; index--) if (last[index].type === "question" && last[index].answer == null) return last[index];
      return null;
    }

    // -------------------------------------------------------- composer
    function renderChips() {
      chips.hidden = uploads.length === 0;
      chips.replaceChildren(...uploads.map((upload) => element("span", { class: `chip${upload.error ? " error" : ""}` },
        upload.url ? element("img", { src: upload.url, alt: "" }) : svg("read"),
        element("span", {}, upload.name), upload.path ? null : spinner(),
        element("button", { type: "button", title: "Remove", "aria-label": "Remove", onclick: () => { removeUpload(upload); renderChips(); } }, svg("x")))));
    }

    function removeUpload(upload) {
      const index = uploads.indexOf(upload);
      if (index >= 0) uploads.splice(index, 1);
    }

    async function attach(files) {
      for (const file of files) {
        const isImage = file.type.startsWith("image/");
        // A data URL: the page's CSP does not allow blob: images.
        const upload = { name: file.name || (isImage ? "image.png" : "file"), url: !isImage ? null : await new Promise((resolve) => { const reader = new FileReader(); reader.onload = () => resolve(reader.result); reader.onerror = () => resolve(null); reader.readAsDataURL(file); }), path: null, error: false };
        uploads.push(upload);
        renderChips();
        try {
          const response = await fetch(`/api/terminals/${id}/upload?name=${encodeURIComponent(upload.name)}`, { method: "POST", body: file });
          if (!response.ok) throw new Error((await response.json().catch(() => ({}))).error || response.statusText);
          upload.path = (await response.json()).path;
        } catch (e) {
          upload.error = true;
          toast(`Could not attach ${upload.name}: ${e.message}`, "error");
          removeUpload(upload);
        }
        renderChips();
      }
    }

    function submit() {
      const text = input.value.trim();
      const ready = uploads.filter((upload) => upload.path);
      if ((!text && !ready.length) || uploads.some((upload) => !upload.path && !upload.error)) return;
      if (!conversation.ready) { toast("The agent is not ready to receive a message", "error"); return; }
      if (conversation.menu) { toast("The agent is waiting for an answer first", "error"); return; }
      if (!send({ t: "send", text, files: ready.map((upload) => upload.path) })) return;
      input.value = "";
      historyAt = null;
      renderSlash();
      uploads.length = 0;
      renderChips();
      grow();
      // Shown at once; the real turn replaces it when the agent sends its request.
      // A slash command may never reach the model, so it does not start "Working".
      const command = text.startsWith("/");
      const parts = command && !ready.length ? [{ type: "event", kind: "command", title: text, detail: "" }]
        : [...(text ? [{ type: "text", text }] : []), ...ready.map((upload) => ({ type: "text", text: `📎 ${upload.name}` }))];
      conversation.turns = [...conversation.turns, { role: "user", parts }];
      if (!command) conversation.working = true;
      following = true;
      renderFeed();
      feed.scrollTop = feed.scrollHeight;
    }

    // The messages of this session, to go back through with the arrows as in a
    // terminal. The log keeps them, so they are there after a reload.
    let historyAt = null; // which message the box shows, or null for what is being written
    let unsent = "";      // what was being written when the arrows were first used
    function sentMessages() {
      const messages = [];
      for (const turn of conversation.turns) {
        if (turn.role !== "user") continue;
        const text = turn.parts.filter((part) => part.type === "text" && !part.text.startsWith("📎")).map((part) => part.text).join("\n").trim()
          || turn.parts.find((part) => part.type === "event" && part.kind === "command")?.title || "";
        if (text && messages.at(-1) !== text) messages.push(text);
      }
      return messages;
    }

    /** The arrow keys move through the messages from the first line (up) or
     *  the last line (down) of the box; elsewhere they move the cursor. */
    function browseHistory(event) {
      if (input.selectionStart !== input.selectionEnd) return;
      const up = event.key === "ArrowUp";
      if (up ? input.value.slice(0, input.selectionStart).includes("\n") : input.value.slice(input.selectionEnd).includes("\n")) return;
      const messages = sentMessages();
      if (up) {
        if (!messages.length || historyAt === 0) return;
        if (historyAt === null) { unsent = input.value; historyAt = messages.length; }
        historyAt = Math.min(historyAt, messages.length) - 1;
      } else {
        if (historyAt === null) return;
        historyAt += 1;
      }
      event.preventDefault();
      const shown = historyAt >= messages.length ? unsent : messages[historyAt];
      if (historyAt >= messages.length) historyAt = null;
      input.value = shown;
      // Going up leaves the cursor at the start, so the next press goes on up.
      input.setSelectionRange(up ? 0 : shown.length, up ? 0 : shown.length);
      grow();
    }

    // ------------------------------------------------------------ sign in
    // Codex's plain ChatGPT login opens a page on the machine of the agent and waits
    // for a callback on its `localhost`: it only works when the browser is that machine.
    const LOCAL_ONLY_LOGINS = new Set(["chat-gpt"]);
    const onThisMachine = ["localhost", "127.0.0.1", "[::1]"].includes(location.hostname);
    let secretFor = null;
    let secretText = "";
    function renderAuth() {
      const auth = conversation.auth;
      const page = auth?.page;
      const methods = (auth && !auth.signed_in ? auth.methods : []).filter((method) => onThisMachine || !LOCAL_ONLY_LOGINS.has(method.id));
      signIn.hidden = !methods.length && !page && !auth?.error;
      if (signIn.hidden) { signIn.replaceChildren(); return; }
      const key = secretFor && methods.find((method) => method.id === secretFor);
      const submitKey = () => { if (secretText) { send({ t: "login", method: key.id, secret: secretText }); secretFor = null; secretText = ""; renderAuth(); } };
      // The instructions of a page the person opened (its code) stay in view until the
      // agent is done with it; a new code can be asked with the same buttons.
      signIn.replaceChildren(...[
        auth?.error ? element("div", { class: "signin-row signin-error" }, svg("warn"), `Signing in failed: ${auth.error}`) : null,
        page ? element("div", { class: "signin-row signin-page" }, page.message) : null,
        page ? element("div", { class: "signin-row" }, element("a", { class: "signin-link", href: page.url, target: "_blank", rel: "noopener noreferrer" }, "Open the page again")) : null,
        !page && !auth?.error ? element("div", { class: "signin-row signin-text" }, "The agent is not signed in.") : null,
        element("div", { class: "signin-row signin-methods" }, ...methods.map((method) => element("button", {
          type: "button", title: method.description || "",
          onclick: () => {
            if (method.secret) { secretFor = method.id; secretText = ""; renderAuth(); signIn.querySelector("input")?.focus(); }
            else send({ t: "login", method: method.id });
          },
        }, method.name || method.id))),
        key ? element("form", { class: "signin-row signin-key", onsubmit: (e) => { e.preventDefault(); submitKey(); } },
          element("input", { type: "password", autocomplete: "off", spellcheck: "false", placeholder: `${key.name || key.id}`, "aria-label": key.name || key.id, value: secretText, oninput: (e) => { secretText = e.target.value; } }),
          element("button", { type: "submit" }, "Sign in")) : null,
      ].filter(Boolean));
    }

    // ------------------------------------------------------------ slash commands
    let slashShown = [];
    let slashAt = 0;
    /** The commands that fit what is typed after the "/" (names starting with it first). */
    function slashMatches() {
      const typed = /^\/(\S*)$/.exec(input.value)?.[1]?.toLowerCase();
      if (typed === undefined) return [];
      const named = (command) => command.name.toLowerCase();
      return [
        ...conversation.commands.filter((command) => named(command).startsWith(typed)),
        ...conversation.commands.filter((command) => !named(command).startsWith(typed) && named(command).includes(typed)),
      ];
    }
    function renderSlash() {
      slashShown = slashMatches();
      slashAt = Math.min(slashAt, Math.max(slashShown.length - 1, 0));
      slash.hidden = !slashShown.length;
      if (!slashShown.length) { slash.replaceChildren(); return; }
      slash.replaceChildren(...slashShown.map((command, index) => element("li", {
        role: "option", "aria-selected": String(index === slashAt),
        // The box keeps the focus: mousedown would take it away.
        onmousedown: (event) => { event.preventDefault(); completeSlash(command); },
      }, element("span", { class: "name" }, `/${command.name}`), command.hint ? element("span", { class: "hint" }, command.hint) : null, element("span", { class: "about" }, command.description))));
      slash.children[slashAt]?.scrollIntoView({ block: "nearest" });
    }
    function completeSlash(command) {
      input.value = `/${command.name} `;
      input.setSelectionRange(input.value.length, input.value.length);
      historyAt = null;
      renderSlash();
      grow();
      input.focus();
    }
    /** Keys of the list while it is open; true when one was taken. */
    function slashKey(event) {
      if (slash.hidden || event.shiftKey || event.altKey || event.ctrlKey || event.metaKey || event.isComposing) return false;
      const command = slashShown[slashAt];
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        slashAt = (slashAt + (event.key === "ArrowDown" ? 1 : slashShown.length - 1)) % slashShown.length;
      } else if (event.key === "Tab" || (event.key === "Enter" && input.value !== `/${command.name}`)) {
        completeSlash(command);
      } else if (event.key === "Escape") {
        slash.hidden = true;
      } else return false;
      event.preventDefault();
      if (!slash.hidden) renderSlash();
      return true;
    }

    function grow(box = input) {
      box.style.height = "auto";
      // The border is outside what scrollHeight measures.
      const wanted = box.scrollHeight + box.offsetHeight - box.clientHeight;
      box.style.height = `${Math.min(wanted, 200)}px`;
      // A scrollbar only once the box stops growing.
      box.style.overflowY = wanted > 200 ? "auto" : "hidden";
    }

    feed.addEventListener("scroll", () => { following = feed.scrollHeight - feed.scrollTop - feed.clientHeight < 80; });
    // The on-screen keyboard takes room from the feed: the end of the
    // conversation stays in view if it was.
    new ResizeObserver(() => { if (following && visible) feed.scrollTop = feed.scrollHeight; }).observe(feed);
    composer.addEventListener("submit", (event) => { event.preventDefault(); submit(); });
    input.addEventListener("input", () => { historyAt = null; slashAt = 0; renderSlash(); grow(); });
    input.addEventListener("blur", () => { slash.hidden = true; });
    input.addEventListener("focus", renderSlash);
    input.addEventListener("keydown", (event) => {
      if (slashKey(event)) return;
      if (event.key === "Enter" && !event.shiftKey && !event.isComposing) { event.preventDefault(); submit(); }
      else if (event.key === "Escape" && conversation.working) { event.preventDefault(); send({ t: "interrupt" }); }
      else if ((event.key === "ArrowUp" || event.key === "ArrowDown") && !event.shiftKey && !event.altKey && !event.ctrlKey && !event.metaKey && !event.isComposing) browseHistory(event);
    });
    input.addEventListener("paste", (event) => {
      const files = [...(event.clipboardData?.files || [])];
      if (files.length) { event.preventDefault(); attach(files); }
    });
    attachButton.type = "button";
    attachButton.addEventListener("click", () => fileInput.click());
    fileInput.addEventListener("change", () => { attach([...fileInput.files]); fileInput.value = ""; });
    stopButton.type = "button";
    stopButton.addEventListener("click", () => send({ t: "interrupt" }));
    root.addEventListener("dragover", (event) => { if (event.dataTransfer.types.includes("Files")) { event.preventDefault(); event.stopPropagation(); root.classList.add("drop"); } });
    root.addEventListener("dragleave", () => root.classList.remove("drop"));
    root.addEventListener("drop", (event) => {
      root.classList.remove("drop");
      if (event.dataTransfer.files.length) { event.preventDefault(); event.stopPropagation(); attach([...event.dataTransfer.files]); }
    });

    renderStatus();
    show();

    return {
      get visible() { return visible; },
      focus: () => input.focus(),
      destroy() { disconnect(); document.removeEventListener("keydown", onEscape); root.remove(); },
    };
  }

  window.CodeenvChat = { mount };
})();
