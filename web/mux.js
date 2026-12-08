// One WebSocket for the whole page, shared by numbered channels (see
// docs/api.md, "The WebSocket"). A channel looks like a WebSocket: onopen,
// onmessage, onclose, send, close and readyState. It does not come back by
// itself when the connection drops: its owner opens a new one, as it did with
// a socket of its own.
(() => {
  const CONNECTING = 0;
  const OPEN = 1;
  const CLOSED = 3;
  const MAX_CHANNELS = 64;
  const encoder = new TextEncoder();

  /** @type {WebSocket | null} */
  let socket = null;
  let socketOpen = false;
  /** Channels by number. */
  const channels = new Map();
  /** Opens waiting for the connection. */
  let waiting = [];
  let nextNumber = 0;

  class Channel {
    constructor(number, kind, params) {
      this.number = number;
      this.kind = kind;
      this.params = params;
      this.readyState = CONNECTING;
      this.onopen = null;
      this.onmessage = null;
      this.onclose = null;
      this.opened = false;
    }

    /** A string is JSON text for the channel; bytes go as they are. */
    send(data) {
      if (this.readyState !== OPEN || !socketOpen) return;
      if (typeof data === "string") {
        socket.send(`{"ch":${this.number},"m":${data}}`);
        return;
      }
      const bytes = data instanceof Uint8Array ? data : new Uint8Array(data);
      const frame = new Uint8Array(bytes.length + 2);
      frame[0] = this.number >> 8;
      frame[1] = this.number & 255;
      frame.set(bytes, 2);
      socket.send(frame);
    }

    sendJSON(message) {
      this.send(JSON.stringify(message));
    }

    close() {
      if (this.readyState === CLOSED) return;
      const wasOpen = this.opened;
      waiting = waiting.filter((channel) => channel !== this);
      // Send before notifying an owner that may open another channel.
      if (socketOpen && (wasOpen || this.sent)) socket.send(JSON.stringify({ op: "close", ch: this.number }));
      this.finish("closed");
    }

    /** The channel ended: say so once, free its number. */
    finish(reason, message = "") {
      if (this.readyState === CLOSED) return;
      this.readyState = CLOSED;
      if (channels.get(this.number) === this) channels.delete(this.number);
      this.onclose?.({ reason, message });
    }
  }

  function freeNumber() {
    // Frames of a closed channel may still be in flight on this socket.
    if (nextNumber < 65536) return nextNumber++;
    socket?.close();
    return -1;
  }

  function connect() {
    if (socket) return;
    const protocol = location.protocol === "https:" ? "wss" : "ws";
    const ws = new WebSocket(`${protocol}://${location.host}/api/ws`);
    ws.binaryType = "arraybuffer";
    socket = ws;
    ws.onopen = () => {
      if (socket !== ws) return;
      socketOpen = true;
      const pending = waiting;
      waiting = [];
      for (const channel of pending) openOnServer(channel);
    };
    ws.onmessage = (event) => {
      if (socket === ws) receive(event.data);
    };
    ws.onclose = () => {
      if (socket !== ws) return;
      socket = null;
      socketOpen = false;
      waiting = [];
      nextNumber = 0;
      // Every channel ends. Their owners decide when to open them again.
      for (const channel of [...channels.values()]) channel.finish("connection");
    };
  }

  function openOnServer(channel) {
    channel.sent = true;
    socket.send(JSON.stringify({ op: "open", ch: channel.number, kind: channel.kind, ...channel.params }));
  }

  function receive(data) {
    if (typeof data !== "string") {
      if (data.byteLength < 2) return;
      const view = new DataView(data);
      const channel = channels.get(view.getUint16(0));
      if (channel?.readyState === OPEN) channel.onmessage?.({ data: data.slice(2) });
      return;
    }
    let frame;
    try {
      frame = JSON.parse(data);
    } catch {
      return;
    }
    const channel = channels.get(frame.ch);
    if (!channel) return;
    if (frame.op === "opened") {
      channel.readyState = OPEN;
      channel.opened = true;
      channel.onopen?.({});
    } else if (frame.op === "closed") {
      channel.finish(frame.reason || "error", frame.message || "");
    } else if ("m" in frame && channel.readyState === OPEN) {
      // `json` is the message itself; `data` is its text, like a WebSocket's.
      channel.onmessage?.({ json: frame.m, get data() { return JSON.stringify(frame.m); } });
    }
  }

  /** Opens a channel. It connects first if needed. */
  function channel(kind, params = {}) {
    const number = channels.size >= MAX_CHANNELS ? -1 : freeNumber();
    const opened = new Channel(number, kind, params);
    if (number < 0) {
      setTimeout(() => opened.finish("error", "too many channels"));
      return opened;
    }
    channels.set(number, opened);
    connect();
    if (socketOpen) openOnServer(opened);
    else waiting.push(opened);
    return opened;
  }

  /** A channel that is opened again whenever it ends, with a pause that grows
   *  while it fails. `handlers`: onopen, onmessage, onclose. */
  function subscribe(kind, params, handlers) {
    let current = null;
    let failures = 0;
    let timer = null;
    let stopped = false;
    const open = () => {
      if (stopped) return;
      const channel = (current = module.channel(kind, params));
      channel.onopen = (event) => {
        failures = 0;
        handlers.onopen?.(event, channel);
      };
      channel.onmessage = (event) => handlers.onmessage?.(event, channel);
      channel.onclose = (event) => {
        if (current !== channel) return;
        current = null;
        handlers.onclose?.(event);
        if (!stopped) timer = setTimeout(open, Math.min(10000, 500 * 2 ** failures++));
      };
    };
    open();
    return {
      get channel() {
        return current;
      },
      close() {
        stopped = true;
        clearTimeout(timer);
        const channel = current;
        current = null;
        channel?.close();
      },
    };
  }

  const module = { channel, subscribe, encoder, CONNECTING, OPEN, CLOSED };
  /** Test support: how many channels are open. */
  module.count = () => channels.size;
  module.kinds = () => [...channels.values()].map((channel) => channel.kind);
  /** Test support: ends the connection as a network failure would. */
  module.drop = () => socket?.close();
  window.mux = module;
})();
