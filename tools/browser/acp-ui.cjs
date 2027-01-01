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
      socket.onmessage({ json: { t: 'draft', first: 0, len: 1, changes: [{ i: 0, part: { type: 'text', text: 'More output' } }], reset: true } });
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
      const auth = { login: 42, signed_in: true, methods: [{ id: 'device', name: 'Device' }], code: { label: 'Code', message: 'Enter the code' } };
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
      const stop = container.querySelector('.chat-stop');
      const send = container.querySelector('.chat-send');
      const gap = parseFloat(getComputedStyle(send.parentElement).columnGap);
      const stopEdge = parseFloat(getComputedStyle(stop, '::after').right);
      const sendEdge = parseFloat(getComputedStyle(send, '::after').left);
      const separateTargets = gap + stopEdge + sendEdge >= 0;
      const oldCode = container.querySelector('.signin-code input');
      oldCode.value = 'do not reuse';
      oldCode.dispatchEvent(new Event('input'));
      socket.onmessage({ json: { t: 'auth', auth: { ...auth, login: 43 } } });
      const replacementCode = container.querySelector('.signin-code input').value;
      const receive = json => socket.onmessage({ json });
      const tick = () => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      const modes = { current: 'default', fixed: false, available: [
        { id: 'default', name: 'Default' }, { id: 'bypass', name: 'Bypass' },
      ] };
      receive({ t: 'modes', modes });
      const mode = container.querySelector('.chat-session-mode');
      mode.value = 'bypass';
      mode.dispatchEvent(new Event('change'));
      if (mode.value !== 'default' || socket.sent.at(-1).id !== 'bypass') throw new Error('Unconfirmed mode shown');
      receive({ t: 'modes', modes: { ...modes, current: 'bypass' } });
      if (mode.value !== 'bypass') throw new Error('Confirmed mode missing');
      const feed = container.querySelector('.chat-feed');
      const rows = Array.from({ length: 30 }, (_, i) => ({
        role: 'assistant', parts: [{ type: 'text', text: `row ${i}\n\n`.repeat(10) }],
      }));
      receive({ ...state, turns: rows });
      await tick();
      feed.scrollTop = feed.scrollHeight;
      await tick();
      if (feed.clientHeight <= 0 || feed.scrollTop < 1000) throw new Error('Expected a scrollable conversation');
      chat.park();
      feed.scrollTop = 0;
      await tick();
      chat.unpark();
      await tick();
      const keptEnd = feed.scrollHeight - feed.scrollTop - feed.clientHeight < 4;

      feed.scrollTop = 900;
      await tick();
      chat.park();
      feed.scrollTop = 40;
      await tick();
      chat.unpark();
      await tick();
      const restoredMiddle = feed.scrollTop;
      feed.scrollTop = 700;
      await tick();
      chat.park();
      feed.scrollTop = 0;
      chat.unpark();
      chat.park();
      await tick();
      feed.scrollTop = 0;
      chat.unpark();
      await tick();
      const rapidSwitch = feed.scrollTop;
      const reading = [...feed.children].find(node => node.getBoundingClientRect().bottom > feed.getBoundingClientRect().top + 1);
      const before = reading.getBoundingClientRect().top;
      chat.park();
      feed.scrollTop = 0;
      receive({ t: 'turns', total: rows.length, changes: [{ i: 0, turn: { role: 'assistant', parts: [{ type: 'text', text: 'short' }] } }] });
      await tick();
      chat.unpark();
      await tick();
      const shift = reading.getBoundingClientRect().top - before;
      const write = { type: 'tool', id: 'write', name: 'Write', kind: 'write', summary: 'notes', input: { content: 'preview' }, truncated: 12000 };
      const whole = { ...write, truncated: undefined, input: { content: 'line of text\n'.repeat(1000) + 'last line' } };
      const turn = part => ({ role: 'assistant', parts: [part] });
      receive({ ...state, turns: [turn(write)] });
      container.querySelector('.step').open = true;
      await tick();
      container.querySelector('.step .show-all').click();
      receive({ t: 'tool', id: write.id, tool: whole });
      await tick();
      const lastLine = container.querySelector('pre.diff')?.textContent.includes('last line');
      receive({ t: 'turns', total: 1, changes: [{ i: 0, turn: turn({ ...write, output: { text: 'write complete' } }) }] });
      await tick();
      const completed = container.querySelector('.step')?.textContent.includes('write complete');

      receive({ t: 'range', from: 0, total: 2, turns: [turn(write)] });
      receive({ t: 'turns', total: 2, changes: [{ i: 1, turn: turn({ type: 'text', text: 'live reply' }) }] });
      await tick();
      const liveReply = container.textContent.includes('live reply');
      // A long turn comes with its last steps; the earlier ones come on demand.
      const shell = (id, extra = {}) => ({ type: 'tool', id, kind: 'shell', name: 'Bash', summary: `echo ${id}`, input: { command: `echo ${id}` }, output: { text: id }, ...extra });
      receive({ ...state, turns: [{ role: 'assistant', parts: [shell('late-1'), shell('late-2')], omitted: 50 }], agents: {} });
      await tick();
      const turnButton = container.querySelector('.turn-earlier');
      const offered = !!turnButton?.textContent.includes('(50)');
      socket.sent.length = 0;
      turnButton.click();
      const asked = socket.sent.find(message => message.t === 'parts');
      const askedTurn = asked?.turn === 0 && asked.from === 10 && asked.to === 50 && turnButton.disabled;
      receive({ t: 'parts', turn: 0, from: 10, parts: Array.from({ length: 40 }, (_, index) => shell(`early-${index}`)) });
      await tick();
      const turnGrown = !!container.querySelector('.turn-earlier')?.textContent.includes('(10)')
        && !!container.querySelector('.steps.group summary')?.textContent.includes('42 steps');

      // The answer being written: only what changed comes, and what did not
      // change keeps its nodes, open or closed as the person left them.
      receive({ t: 'draft', first: 0, len: 3, reset: true, changes: [0, 1, 2].map(i => ({ i, part: shell(`run-${i}`) })) });
      await tick();
      const liveKey = '.steps.group[data-chat-key="steps:run-0:live"]';
      const group = container.querySelector(liveKey);
      const row = group.querySelector('details.step');
      group.open = false;
      row.open = true;
      receive({ t: 'draft', first: 0, len: 4, reset: false, changes: [{ i: 3, part: { type: 'text', text: 'streaming' } }] });
      await tick();
      const keptNodes = container.querySelector(liveKey) === group && !group.open && row.open && container.textContent.includes('streaming');
      receive({ t: 'draft', first: 0, len: 4, reset: false, changes: [{ i: 2, part: shell('run-2', { output: { text: 'changed' } }) }] });
      await tick();
      const regrouped = container.querySelector(liveKey);
      const keptClosed = !regrouped.open && regrouped.querySelector('details.step') === row && row.open;

      receive({ t: 'turns', total: 1, changes: [] });
      receive({ t: 'draft', first: 45, len: 46, reset: true, changes: [{ i: 45, part: { type: 'text', text: 'latest words' } }] });
      await tick();
      const draftButton = container.querySelector('.turn-earlier[data-parts="draft"]');
      socket.sent.length = 0;
      draftButton.click();
      const askedDraft = socket.sent.find(message => message.t === 'parts');
      const askedForDraft = askedDraft?.turn === null && askedDraft.from === 5 && askedDraft.to === 45;
      receive({ t: 'parts', turn: null, from: 5, parts: Array.from({ length: 40 }, (_, index) => ({ type: 'text', text: `said ${5 + index}` })) });
      await tick();
      const draftGrown = container.textContent.includes('said 44') && !!container.querySelector('.turn-earlier[data-parts="draft"]')?.textContent.includes('(5)');

      const helperWrite = { ...write, id: 'helper-write' };
      const helper = { title: 'Inspector', working: true, turns: [], omitted: 2, draft: [helperWrite] };
      receive({ ...state, turns: [], agents: { helper } });
      container.querySelector('.tb-chip').click();
      container.querySelector('.detail-body .step').open = true;
      await tick();
      container.querySelector('.detail-body .step .show-all').click();
      receive({ t: 'tool', id: helperWrite.id, tool: { ...whole, id: helperWrite.id } });
      await tick();
      const helperExpanded = container.querySelector('.detail-body pre.diff')?.textContent.includes('last line');
      container.querySelector('.agent-earlier').click();
      const keptDetail = container.querySelector('.detail-body pre.diff')?.textContent.includes('last line');
      receive({ t: 'agent', id: 'helper', ...helper, omitted: 3, draft: [{ type: 'text', text: 'new step' }] });
      receive({ t: 'agent_range', id: 'helper', from: 0, parts: [{ type: 'text', text: 'first step' }, { type: 'text', text: 'second step' }] });
      await tick();
      const earlier = container.querySelector('.detail-body').textContent.includes('first step');

      receive({ ...state, turns: [], agents: { helper } });
      container.querySelector('.agent-earlier').click();
      const loading = !!container.querySelector('.agent-earlier:disabled .spin');
      socket.readyState = 3;
      socket.onclose();
      const stopped = !!container.querySelector('.agent-earlier:enabled');
      chat.destroy();
      return { offered, askedTurn, turnGrown, keptNodes, keptClosed, askedForDraft, draftGrown, shift, restoredMiddle, rapidSwitch, keptEnd, separateTargets, keptDetail, loading, stopped, disconnected, sent, cleared, stayedOpen, bubbled, remaining, codeVisible, codeReply, replacementCode, liveReply, lastLine, completed, helperExpanded, earlier };
    });
    assert.ok(Math.abs(result.shift) < 1, 'a change above the hidden turn preserves its screen position');
    assert.equal(result.restoredMiddle, 900, 'return to the reading position after a partial reset');
    assert.equal(result.rapidSwitch, 700, 'rapid switches retain the original reading position');
    assert.ok(result.keptEnd, 'a conversation that came back at the top returns to where it was');
    assert.ok(result.separateTargets, 'Stop and Send hit areas do not overlap');
    assert.ok(result.keptDetail, 'showing progress preserves an expanded tool');
    assert.ok(result.loading, 'loading earlier steps shows progress');
    assert.ok(result.stopped, 'a disconnected helper stops showing progress');
    assert.ok(result.liveReply, 'a history response cannot hide a new turn');
    assert.ok(result.lastLine, 'the full file includes its last line');
    assert.ok(result.completed, 'the completion replaces the expanded preview');
    assert.ok(result.helperExpanded, 'full files open in the helper drawer');
    assert.ok(result.earlier, 'earlier steps survive a streaming update');
    assert.ok(result.offered, 'a long turn offers its earlier steps');
    assert.ok(result.askedTurn, 'the earlier steps of a turn are asked for, 40 at a time');
    assert.ok(result.turnGrown, 'earlier steps join the turn above what it had');
    assert.ok(result.keptNodes, 'an update of the answer being written keeps the steps that did not change');
    assert.ok(result.keptClosed, 'a group the person closed stays closed, and its open rows stay open');
    assert.ok(result.askedForDraft, 'the earlier steps of the answer being written are asked for');
    assert.ok(result.draftGrown, 'earlier steps join the answer being written');
    assert.equal(result.codeReply.login, 42);
    assert.equal(result.replacementCode, '', 'do not carry a code into another login');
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
