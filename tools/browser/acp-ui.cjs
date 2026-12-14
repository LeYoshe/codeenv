const assert = require('node:assert/strict');
const quiet = require('./quiet.cjs');

// Exercise the shipped ACP UI with controlled socket and upload failures.
module.exports = async function checkAcpUi(browser, url) {
  const page = await quiet(browser);
  try {
    await page.goto(url);
    const result = await page.evaluate(async () => {
      const sockets = [];
      class Socket {
        static OPEN = 1;
        readyState = 0;
        sent = [];
        constructor() { sockets.push(this); }
        send(text) { this.sent.push(JSON.parse(text)); }
        close() { this.readyState = 3; }
      }
      // The page talks through channels of one shared connection.
      window.mux = { OPEN: 1, channel: () => new Socket() };
      const uploads = [];
      window.fetch = () => new Promise((resolve, reject) => uploads.push({ resolve, reject }));
      function element(tag, attrs, ...children) {
        const node = document.createElement(tag);
        for (const [key, value] of Object.entries(attrs || {})) {
          if (value == null || value === false) continue;
          if (key.startsWith('on')) node.addEventListener(key.slice(2), value);
          else if (key === 'html') node.innerHTML = value;
          else node.setAttribute(key, value === true ? '' : value);
        }
        for (const child of children.flat()) if (child != null && child !== false) node.append(child);
        return node;
      }
      const container = document.body.appendChild(document.createElement('div'));
      const chat = CodeenvChat.mount({ container, id: 'browser-test', element, toast: () => {} });
      const input = container.querySelector('.chat-input');
      const submit = () => container.querySelector('.chat-composer').dispatchEvent(new Event('submit', { cancelable: true }));
      input.value = 'keep my message';
      submit();
      const disconnected = input.value;
      const socket = sockets[0];
      socket.readyState = Socket.OPEN;
      socket.onopen();
      socket.onmessage({ json: { t: 'state', turns: [], ready: true, working: false } });
      submit();
      const sent = socket.sent[0];
      const cleared = input.value;
      const state = { t: 'state', turns: [{ role: 'assistant', parts: [{ type: 'tool', id: 'tool-1', kind: 'shell', name: 'Bash', summary: 'echo test', input: { command: 'echo test' }, output: { text: 'test' } }] }], ready: true, working: false };
      socket.onmessage({ json: state });
      container.querySelector('details.step').open = true;
      socket.onmessage({ json: { t: 'draft', parts: [{ type: 'text', text: 'More output' }] } });
      const stayedOpen = container.querySelector('details.step').open;
      const root = container.querySelector('.chat');
      let bubbled = 0;
      container.addEventListener('drop', () => bubbled++);
      const drop = name => {
        const transfer = new DataTransfer();
        transfer.items.add(new File(['x'], name, { type: 'text/plain' }));
        root.dispatchEvent(new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: transfer }));
      };
      drop('first.txt');
      container.querySelector('.chip button').click();
      drop('second.txt');
      uploads[0].reject(new Error('failed after removal'));
      await new Promise(resolve => setTimeout(resolve, 0));
      const remaining = container.querySelector('.chat-chips').textContent;
      uploads[1].resolve({ ok: true, json: async () => ({ path: '/uploads/second.txt' }) });
      await new Promise(resolve => setTimeout(resolve, 0));
      const auth = { signed_in: true, methods: [{ id: 'device', name: 'Device' }], code: { label: 'Code', message: 'Enter the code' } };
      socket.onmessage({ json: { t: 'auth', auth } });
      const codeVisible = !container.querySelector('.chat-signin').hidden && !!container.querySelector('.signin-code input');
      if (codeVisible) {
        const field = container.querySelector('.signin-code input');
        field.value = 'good';
        field.dispatchEvent(new Event('input'));
        socket.readyState = 3;
        container.querySelector('.signin-code').dispatchEvent(new Event('submit', { cancelable: true }));
        socket.readyState = Socket.OPEN;
        container.querySelector('.signin-code').dispatchEvent(new Event('submit', { cancelable: true }));
      }
      const codeReply = socket.sent.find(message => message.t === 'login_code');
      chat.destroy();
      return { disconnected, sent, cleared, stayedOpen, bubbled, remaining, codeVisible, codeReply };
    });
    assert.equal(result.codeVisible, true, 'a login code without a page remains answerable');
    assert.equal(result.codeReply?.text, 'good', 'a disconnected submit preserves the code for retry');
    assert.equal(result.disconnected, 'keep my message');
    assert.equal(result.sent.text, 'keep my message');
    assert.equal(result.cleared, '');
    assert.equal(result.stayedOpen, true);
    assert.equal(result.bubbled, 0);
    assert.match(result.remaining, /second.txt/);
    console.log('PASS ACP preserves disconnected messages, open tools, and unrelated attachments; drops stay in the conversation');
  } finally { await page.close(); }
};
