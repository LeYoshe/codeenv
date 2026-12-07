const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const { test } = require('node:test');
function page() {
  const sockets = [];
  class WebSocket {
    constructor() { this.sent = []; sockets.push(this); }
    send(data) { this.sent.push(data); }
    close() { this.onclose(); }
    receive(value) { this.onmessage({ data: JSON.stringify(value) }); }
  }
  const window = {};
  vm.runInNewContext(fs.readFileSync(require.resolve('../../web/mux.js'), 'utf8'), {
    window, WebSocket, location: { protocol: 'http:', host: 'localhost' },
    TextEncoder, Uint8Array, DataView, setTimeout, clearTimeout,
  });
  return { mux: window.mux, sockets };
}
test('late frames cannot open, write to, or close a replacement channel', () => {
  const { mux, sockets } = page();
  const old = mux.channel('terminal');
  const ws = sockets[0]; ws.onopen();
  let replacement;
  old.onclose = () => { replacement = mux.channel('terminal'); };
  old.close();
  assert.notEqual(old.number, replacement.number);
  assert.equal(JSON.parse(ws.sent[1]).op, 'close');
  assert.equal(JSON.parse(ws.sent[2]).op, 'open');
  let events = 0;
  replacement.onopen = replacement.onmessage = replacement.onclose = () => events++;
  ws.receive({ op: 'opened', ch: old.number });
  ws.receive({ ch: old.number, m: { stale: true } });
  ws.onmessage({ data: new Uint8Array([0, old.number, 99]).buffer });
  ws.receive({ op: 'closed', ch: old.number });
  assert.equal(events, 0);
  ws.receive({ op: 'opened', ch: replacement.number });
  assert.equal(events, 1);
  assert.equal(replacement.readyState, mux.OPEN);
  assert.doesNotThrow(() => ws.onmessage({ data: new ArrayBuffer(1) }));
});
test('numbers restart only on a new socket, including reentrant reconnection', () => {
  const { mux, sockets } = page();
  const old = mux.channel('terminal'); sockets[0].onopen();
  let replacement;
  old.onclose = () => { replacement = mux.channel('terminal'); };
  sockets[0].close();
  assert.equal(sockets.length, 2);
  sockets[1].onopen();
  sockets[0].receive({ op: 'closed', ch: old.number });
  assert.equal(replacement.readyState, mux.CONNECTING);
  sockets[1].receive({ op: 'opened', ch: replacement.number });
  assert.equal(replacement.readyState, mux.OPEN);
});
