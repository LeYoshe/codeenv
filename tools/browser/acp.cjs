// Drives the real page with a stand-in ACP agent (tests/support/acp_agent.py):
// no terminal, a permission to give, the cost line. No account or network.
const fs = require('node:fs/promises');
const os = require('node:os');
const path = require('node:path');
const net = require('node:net');
const { spawn } = require('node:child_process');
const playwright = require('playwright');
// BROWSER=webkit checks the layout with Safari's engine.
const engine = playwright[process.env.BROWSER || 'chromium'];
const assert = require('node:assert/strict');
const quiet = require('./quiet.cjs');

const repository = path.resolve(__dirname, '../..');
const binary = process.env.CODEENV_BINARY || path.join(repository, 'target/debug/codeenv');
const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
const processes = [];
let browser, temporary;

function start(args) {
  const child = spawn(binary, args, { cwd: repository, stdio: ['ignore', 'pipe', 'pipe'] });
  child.log = '';
  child.stdout.on('data', data => child.log += data);
  child.stderr.on('data', data => child.log += data);
  processes.push(child);
  return child;
}
async function waitFor(check, child, what) {
  for (let attempt = 0; attempt < 100; attempt++) {
    if (child.exitCode !== null) throw new Error(child.log);
    try { if (await check()) return; } catch {}
    await pause(100);
  }
  throw new Error(`${what} did not start: ${child.log}`);
}

(async () => {
  temporary = await fs.mkdtemp(path.join(os.tmpdir(), 'codeenv-acp-'));
  const workspace = path.join(temporary, 'workspace');
  const data = path.join(temporary, 'data');
  await fs.mkdir(workspace); await fs.mkdir(data);
  await fs.mkdir(path.join(workspace, 'sub')); await fs.mkdir(path.join(workspace, 'pinned'));
  const probe = net.createServer();
  await new Promise(resolve => probe.listen(0, '127.0.0.1', resolve));
  const port = probe.address().port;
  await new Promise(resolve => probe.close(resolve));
  const url = `http://127.0.0.1:${port}`;
  const agent = path.join(repository, 'tests/support/acp_agent.py');
  const config = path.join(temporary, 'config.toml');
  await fs.writeFile(config, `listen = "127.0.0.1:${port}"\nroot = ${JSON.stringify(workspace)}\ndata_dir = ${JSON.stringify(data)}\nshell = "/bin/sh"\n[auth]\nmode = "insecure"\nuser = "test@example.com"\n[[buttons]]\nname = "Fake agent"\nmode = "acp"\ndescription = "Answers and asks for permission"\ncommand = ${JSON.stringify('python3 ' + agent)}\n[[buttons]]\nname = "Pinned agent"\nmode = "acp"\nanywhere = false\ncwd = ${JSON.stringify(path.join(workspace, 'pinned'))}\ncommand = ${JSON.stringify('python3 ' + agent)}\n[[buttons]]\nname = "No key agent"\nmode = "acp"\ncommand = ${JSON.stringify('ACP_NEED_LOGIN=1 python3 ' + agent)}\n[[buttons]]\nname = "Fixed agent"\nmode = "acp"\nacp_mode = "bypassPermissions"\ncommand = ${JSON.stringify('python3 ' + agent)}\n[[buttons]]\nname = "Plain terminal"\ncommand = "/bin/sh"\n`);
  const daemon = start(['ptyd', '--socket', path.join(data, 'ptyd.sock'), '--scrollback', '100']);
  await waitFor(() => daemon.log.includes('listening on'), daemon, 'The daemon');
  const server = start(['-c', config]);
  await waitFor(async () => (await fetch(url + '/api/me')).ok, server, 'The server');

  // SCROLLBARS=1 keeps the scrollbars that some systems always show.
  browser = await engine.launch({ executablePath: process.env.BROWSER ? undefined : process.env.CHROME_PATH, headless: true, ignoreDefaultArgs: process.env.SCROLLBARS ? ['--hide-scrollbars'] : undefined });
  const page = await quiet(browser, { viewport: { width: 1280, height: 800 } });
  // Counts the WebSockets the page opens: it must keep one.
  await page.context().addInitScript(() => {
    const Native = window.WebSocket;
    window.__sockets = 0;
    window.WebSocket = class extends Native { constructor(...args) { super(...args); window.__sockets++; } };
  });
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  // Ending a session closes its WebSocket, which Safari reports in the console.
  page.on('console', message => { if (message.type() === 'error' && !message.text().startsWith('WebSocket connection to')) errors.push(message.text()); });
  await page.goto(url);

  // The first visit starts a tour that can be skipped; the help button starts it again.
  const first = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  await first.goto(url);
  await first.locator('#tour .tour-card').waitFor();
  assert.equal(await first.locator('.tour-title').textContent(), 'Commands');
  assert.ok(await first.locator('.tour-card').getAttribute('data-side'), 'the bubble points at the part');
  await first.screenshot({ path: path.join(temporary, 'tour.png') });
  await first.keyboard.press('ArrowRight');
  assert.equal(await first.locator('.tour-title').textContent(), 'Files');
  await first.screenshot({ path: path.join(temporary, 'tour-files.png') });
  await first.keyboard.press('Escape');
  await first.locator('#tour').waitFor({ state: 'detached' });
  await first.reload();
  await first.locator('#buttons .cmd-btn').first().waitFor();
  assert.equal(await first.locator('#tour').count(), 0, 'skipped once, not shown again');
  await first.locator('#help-btn').click();
  await first.locator('#tour .tour-card').waitFor();
  for (let step = 0; step < 6; step++) await first.locator('.tour-card .primary-btn', { hasText: 'Next' }).click();
  await first.locator('.tour-card .primary-btn', { hasText: 'Done' }).click();
  await first.locator('#tour').waitFor({ state: 'detached' });
  await first.close();
  // With nothing open, the screen says what can be started and where things are.
  await page.locator('#empty:not([hidden]) .cmd-card', { hasText: 'Fake agent' }).waitFor();
  assert.match(await page.locator('#home-command-list').textContent(), /Answers and asks for permission/, 'a command shows its description');
  assert.equal(await page.locator('#home-command-list .cmd-card').count(), 5, 'the commands of the configuration, nothing else');
  assert.doesNotMatch(await page.locator('#home-command-list').textContent(), /python3/, 'the command line is not shown');
  assert.match(await page.locator('#home-command-list .cmd-card', { hasText: 'Fixed agent' }).textContent(), /conversation with a coding agent/i, 'a card without a description says what it opens');
  assert.equal(await page.locator('#home-command-list .cmd-card.add').count(), 0, 'no card to add a command');
  await page.locator('.home-card h2', { hasText: 'Commands' }).waitFor();
  assert.equal(await page.locator('#home-map').count(), 0, 'no drawing: the tour explains the page');
  await page.screenshot({ path: path.join(temporary, 'home.png') });
  // "New" asks which command to start.
  await page.locator('#tab-new').click();
  await page.locator('#choose-dialog[open] .cmd-card', { hasText: 'Pinned agent' }).waitFor();
  assert.equal(await page.locator('#choose-list .cmd-card').count(), 5, 'the same commands');
  await page.screenshot({ path: path.join(temporary, 'choose.png') });
  await page.keyboard.press('Escape');
  await page.locator('#choose-dialog[open]').waitFor({ state: 'detached' });
  // Commands are configuration: the page does not add or edit them.
  assert.equal(await page.locator('.cmd-btn.add').count(), 0, 'no button to add a command');
  assert.equal(await page.locator('#button-dialog').count(), 0);
  // A command that does not run anywhere stays out of the folders' menu, and
  // the server holds it to its folder.
  await page.locator('.node.dir .name', { hasText: /^sub$/ }).click({ button: 'right' });
  await page.locator('#ctxmenu button', { hasText: 'Fake agent' }).waitFor();
  assert.equal(await page.locator('#ctxmenu button', { hasText: 'Pinned agent' }).count(), 0, 'not offered in a folder');
  assert.equal(await page.locator('#ctxmenu button', { hasText: 'Open terminal here' }).count(), 0, 'the commands replace it');
  await page.keyboard.press('Escape');
  const asked = await page.evaluate(async () => {
    const me = await (await fetch('/api/me')).json();
    const button = me.global_buttons.find(b => b.name === 'Pinned agent');
    const response = await fetch('/api/terminals', { method: 'POST', headers: { 'content-type': 'application/json', origin: location.origin }, body: JSON.stringify({ button: button.id, cwd: 'sub', title: 'pinned' }) });
    const terminal = await response.json();
    await fetch('/api/terminals/' + terminal.id, { method: 'DELETE' });
    return terminal.cwd;
  });
  assert.match(asked, /\/pinned$/, 'the folder asked for is ignored');

  // The command opens as a conversation. There is no terminal and no switch.
  await page.locator('.cmd-btn', { hasText: 'Fake agent' }).click();
  await page.locator('#session-form input[name=label]').fill('Agent');
  await page.locator('#session-form .primary-btn').click();
  await page.locator('.chat-acp').waitFor();
  assert.equal(await page.locator('.xterm-screen').count(), 0, 'an ACP session has no terminal');
  assert.equal(await page.locator('.view-modes').count(), 0, 'and no terminal/chat switch');
  await page.locator('.chat-status', { hasText: /^Ready/ }).waitFor();

  // Nothing hides in the box of a fresh conversation, with scrollbars that stay visible.
  const fresh = await page.locator('.chat-input').evaluate(node => ({ h: node.clientHeight, sh: node.scrollHeight, w: node.clientWidth, sw: node.scrollWidth, ov: getComputedStyle(node).overflow }));
  console.log('fresh composer', JSON.stringify(fresh));
  await page.screenshot({ path: path.join(temporary, 'fresh.png') });
  assert.ok(fresh.sh <= fresh.h + 1 && fresh.sw <= fresh.w + 1, 'the empty box shows no scrollbar');
  // The model and the effort the agent offers are lists in the header.
  const model = page.locator('.view.active .chat-session-option[aria-label="Model"]');
  await model.waitFor();
  assert.equal(await page.locator('.view.active .chat-session-option').count(), 2, 'the model and the effort');
  assert.equal(await model.inputValue(), 'fast');
  await model.selectOption({ label: 'Deep' });
  await page.waitForTimeout(600);
  assert.equal(await model.inputValue(), 'deep', 'the choice is kept once the agent has answered');
  await page.locator('.view.active .chat-session-option[aria-label="Effort"]').selectOption('high');
  await page.waitForTimeout(600);
  assert.equal(await page.locator('.view.active .chat-session-option[aria-label="Effort"]').inputValue(), 'high');
  // The folder the agent was started in is shown, discreetly.
  const folder = page.locator('.view.active .chat-cwd');
  await folder.waitFor();
  assert.match(await folder.textContent(), /^…\/workspace(\/sub)?$|\/workspace(\/sub)?$/, 'the end of the folder of the session');
  assert.match(await folder.getAttribute('title'), /started in .*\/workspace/);
  // The tab says which command started the session, under its name.
  assert.equal(await page.locator('.tab.active .t-sub').textContent(), 'Fake agent');
  // Renaming a tab stays open past the periodic refresh of the lists.
  await page.locator('.tab.active .t-title').dblclick();
  const field = page.locator('.tab.active .t-title input');
  await field.waitFor();
  await page.waitForTimeout(5000);
  assert.equal(await field.count(), 1, 'the field is still there after the lists refreshed');
  await field.fill('Renamed');
  await field.press('Enter');
  await page.locator('.tab.active .t-title', { hasText: 'Renamed' }).waitFor();
  await page.locator('#term-list li .title', { hasText: 'Renamed' }).waitFor();
  // The lists are refreshed every few seconds, but drawn again only when they
  // changed: a button of the list must not be replaced under the pointer.
  await page.evaluate(() => document.querySelector('#term-list li').setAttribute('data-kept', '1'));
  await page.waitForTimeout(9000);
  assert.equal(await page.locator('#term-list li[data-kept]').count(), 1, 'an unchanged list is not drawn again');
  // The menu of a session has no "new session in this folder".
  await page.locator('.tab.active').click({ button: 'right' });
  await page.locator('#ctxmenu button', { hasText: 'Rename' }).waitFor();
  assert.equal(await page.locator('#ctxmenu button', { hasText: 'New session' }).count(), 0);
  await page.keyboard.press('Escape');
  await page.locator('.chat-input').fill('hello from the browser');
  await page.keyboard.press('Enter');
  await page.locator('.chat-menu .menu-title', { hasText: 'Allow Bash?' }).waitFor();
  await page.locator('.chat-menu', { hasText: 'echo hi' }).waitFor();
  await page.screenshot({ path: path.join(temporary, 'permission.png') });
  await page.locator('.chat-menu button', { hasText: 'Yes' }).click();
  await page.locator('.chat-feed', { hasText: 'Permission: allow' }).waitFor();
  await page.locator('.chat-feed', { hasText: 'You said: hello from the browser' }).waitFor();
  await page.locator('.chat-status', { hasText: /^Ready/ }).waitFor();
  await page.locator('.chat-status', { hasText: 'Ready · Deep' }).waitFor();
  const usage = await page.locator('.chat-usage').textContent();
  assert.match(usage, /context 12k \/ 1\.0M/);
  assert.match(usage, /\$0\.01/);
  await page.screenshot({ path: path.join(temporary, 'answer.png') });
  // Another mode, named by the agent: it stops asking.
  await page.locator('.chat-session-mode').selectOption({ label: 'Bypass' });
  await page.locator('.chat-input').fill('no questions');
  await page.keyboard.press('Enter');
  await page.locator('.chat-feed', { hasText: 'Permission: bypass' }).waitFor();
  assert.equal(await page.locator('.chat-menu:not([hidden])').count(), 0);
  // A helper agent: one call in the conversation, its work inside it.
  await page.locator('.chat-input').fill('run helper');
  await page.keyboard.press('Enter');
  const helper = page.locator('.chat-feed .step', { hasText: 'Look around' }).first();
  await helper.waitFor();
  await page.locator('.chat-feed', { hasText: 'The helper said it is fine.' }).waitFor();
  await helper.locator('summary').first().click();
  await helper.locator('.agent').waitFor();
  assert.match(await helper.locator('.agent').textContent(), /a\.md/, 'the helper shows its read');
  assert.match(await helper.textContent(), /a\.md is fine/, 'and its report is the result');
  await page.screenshot({ path: path.join(temporary, 'helper.png') });

  // A helper in the background is listed under the conversation, with a box,
  // that grows with the text, to write to it.
  await page.locator('.chat-input').fill('background helper');
  await page.keyboard.press('Enter');
  const panel = page.locator('.chat-agents');
  await panel.locator('.agent-row', { hasText: 'Watch' }).waitFor();
  // While it works it is in the list, not in the text of the conversation.
  assert.equal(await page.locator('.chat-feed .step', { hasText: 'Watch' }).count(), 0, 'not in the text while it works');
  await panel.locator('.agent-row summary').click();
  assert.equal(await page.locator('.agent-message').count(), 0, 'a helper cannot be written to');
  await page.screenshot({ path: path.join(temporary, 'helper-message.png') });

  // When it has reported, it leaves the list and its call is in the text, with the report.
  await page.locator('.chat-input').fill('finish background');
  await page.keyboard.press('Enter');
  await panel.locator('.agent-row').waitFor({ state: 'detached' });
  const done = page.locator('.chat-feed .step', { hasText: 'Watch' });
  await done.waitFor();
  assert.equal(await done.evaluate(node => node.open), false, 'a closed line');
  // A command that goes on in the background is listed with its output and a
  // Stop button, not in the text; once stopped, its call is in the text.
  await page.locator('.chat-input').fill('background command');
  await page.keyboard.press('Enter');
  const row = panel.locator('.agent-row', { hasText: 'sleep 60' });
  await row.waitFor();
  await page.locator('.chat-status', { hasText: /^Ready/ }).waitFor();
  await page.screenshot({ path: path.join(temporary, 'background-command.png') });
  assert.equal(await page.locator('.chat-feed .step', { hasText: 'Wait a minute' }).count(), 0, 'the running command stays out of the text');
  await row.locator('.agent-stop').click();
  await row.waitFor({ state: 'detached' });
  const command = page.locator('.chat-feed .step', { hasText: 'Wait a minute' });
  await command.waitFor();
  // Questions are answered in the conversation, one after the other.
  await page.locator('.chat-input').fill('ask me');
  await page.keyboard.press('Enter');
  const card = page.locator('.ask');
  await card.waitFor();
  await card.locator('.ask-item.live', { hasText: 'Which color?' }).waitFor();
  await page.screenshot({ path: path.join(temporary, 'question.png') });
  await card.locator('.ask-option', { hasText: 'Blue' }).click();
  await card.locator('.ask-item.live', { hasText: 'Which extras?' }).waitFor();
  await card.locator('.ask-option', { hasText: 'A' }).click();
  await card.locator('.ask-option.ticked', { hasText: 'A' }).waitFor();
  await card.locator('.ask-submit').click();
  await page.locator('.chat-feed', { hasText: 'Answers:' }).waitFor();
  await card.locator('.ask-answer').waitFor();
  assert.equal(await page.locator('.chat-menu:not([hidden])').count(), 0);
  // A mode set by the configuration is applied, and the person cannot change it.
  await page.locator('.cmd-btn', { hasText: 'Fixed agent' }).click();
  await page.locator('#session-form input[name=label]').fill('Fixed');
  await page.locator('#session-form .primary-btn').click();
  const fixed = page.locator('.view.active .chat-session-mode');
  await page.locator('.tab.active', { hasText: 'Fixed' }).waitFor();
  await page.locator('.view.active .chat-session-mode:not([hidden])').waitFor();
  assert.equal(await fixed.inputValue(), 'bypassPermissions');
  assert.equal(await fixed.isDisabled(), true, 'the selector is locked');
  // Closing its tab asks: minimizing keeps the session in the list.
  await page.locator('.tab.active .t-close').click();
  await page.locator('#close-dialog[open]').waitFor();
  // Minimize on the left, End session on the right, the same size.
  const hide = await page.locator('#close-hide').boundingBox();
  const end = await page.locator('#close-end').boundingBox();
  assert.ok(hide.x < end.x, 'Minimize is on the left of End session');
  assert.ok(Math.abs(hide.width - end.width) < 1 && Math.abs(hide.height - end.height) < 1, 'both buttons have the same size');
  await page.locator('#close-hide').click();
  await page.locator('.tab', { hasText: 'Fixed' }).waitFor({ state: 'detached' });
  await page.locator('#term-list li', { hasText: 'Fixed' }).waitFor();
  // It is still running: open it again, then end it.
  await page.locator('#term-list li', { hasText: 'Fixed' }).click();
  await page.locator('.tab', { hasText: 'Fixed' }).waitFor();
  await page.locator('.tab.active .t-close').click();
  await page.locator('#close-end').click();
  await page.locator('.tab', { hasText: 'Fixed' }).waitFor({ state: 'detached' });
  await page.locator('#term-list li', { hasText: 'Fixed' }).waitFor({ state: 'detached' });
  // An agent that cannot start says why in the conversation itself.
  await page.locator('.cmd-btn', { hasText: 'No key agent' }).click();
  await page.locator('#session-form input[name=label]').fill('NoKey');
  await page.locator('#session-form .primary-btn').click();
  await page.locator('.tab.active', { hasText: 'NoKey' }).waitFor();
  await page.locator('.view.active .chat-empty.error', { hasText: 'FAKE_KEY' }).waitFor();
  await page.locator('.tab.active .t-close').click();
  await page.locator('#close-end').click();
  await page.locator('.tab', { hasText: 'NoKey' }).waitFor({ state: 'detached' });
  // Cancelling closes nothing.
  await page.locator('.tab.active .t-close').click();
  await page.locator('#close-dialog[open]').waitFor();
  await page.locator('#close-cancel').click();
  await page.locator('.tab', { hasText: 'Agent' }).waitFor();
  // The text is larger by default, and its size can be changed and is kept.
  const sizeOf = () => page.locator('.chat-feed .md').first().evaluate(node => node.getBoundingClientRect().height / node.scrollHeight);
  assert.equal(await page.locator('.zoom-value').textContent(), '115%');
  const before = await page.locator('.chat-input').evaluate(node => node.getBoundingClientRect().height);
  await page.locator('.chat-zoom button[aria-label="Larger text"]').click();
  assert.equal(await page.locator('.zoom-value').textContent(), '130%');
  await page.screenshot({ path: path.join(temporary, 'zoom.png') });
  const layout = await page.evaluate(() => {
    const box = element => element.getBoundingClientRect();
    const chat = box(document.querySelector('.chat'));
    const composer = box(document.querySelector('.chat-composer'));
    const feed = box(document.querySelector('.chat-feed'));
    return { fits: composer.bottom <= chat.bottom + 1 && feed.top >= chat.top && feed.bottom <= composer.top + 1 };
  });
  assert.equal(layout.fits, true, 'the larger conversation still fits the page');
  await page.reload();
  await page.locator('.chat-acp').waitFor();
  assert.equal(await page.locator('.zoom-value').textContent(), '130%', 'the size is kept');
  await page.locator('.zoom-value').click();
  assert.equal(await page.locator('.zoom-value').textContent(), '115%', 'and can be reset');
  // One WebSocket carries the terminals, the conversations and the lists.
  const terminalOutput = (id, needle) => page.evaluate(async ([id, needle]) => new Promise((resolve, reject) => {
    const channel = mux.channel('terminal', { id, cols: 80, rows: 24 });
    let output = '';
    const timeout = setTimeout(() => { channel.close(); reject(new Error('snapshot missing ' + needle)); }, 8000);
    channel.onmessage = event => {
      if (typeof event.data !== 'string') output += new TextDecoder().decode(event.data);
      if (output.includes(needle)) { clearTimeout(timeout); channel.close(); resolve(); }
    };
  }), [id, needle]);
  const openPlain = async label => {
    await page.locator('.cmd-btn', { hasText: 'Plain terminal' }).click();
    await page.locator('#session-form input[name=label]').fill(label);
    await page.locator('#session-form .primary-btn').click();
    await page.locator('.tab.active .t-title', { hasText: label }).waitFor();
    await page.locator('.tab.active:not(.connecting)').waitFor();
    await page.locator('.view.active .xterm-helper-textarea').focus();
    await page.keyboard.type(`echo MUX_${label}`);
    await page.keyboard.press('Enter');
  };
  await openPlain('One');
  await openPlain('Two');
  const ids = await page.evaluate(async () => { const all = await (await fetch('/api/terminals')).json(); return ['One', 'Two'].map(title => all.find(t => t.title === title).id); });
  await terminalOutput(ids[0], 'MUX_One');
  await terminalOutput(ids[1], 'MUX_Two');
  assert.equal(await page.evaluate(() => window.__sockets), 1, 'a single WebSocket for the whole page');
  const kinds = await page.evaluate(() => mux.kinds());
  assert.ok(kinds.filter(kind => kind === 'terminal').length >= 2 && kinds.includes('sessions') && kinds.includes('fs'), JSON.stringify(kinds));

  // The ports are pushed only while the panel is open.
  const portsOpen = () => page.evaluate(() => mux.kinds().includes('ports'));
  const portsPanel = page.locator('#panel-ports .panel-toggle');
  const collapsedNow = () => page.locator('#panel-ports').evaluate(node => node.classList.contains('collapsed'));
  if (await collapsedNow()) await portsPanel.click();
  await pause(500);
  assert.equal(await portsOpen(), true, 'the ports channel is open with the panel');
  await portsPanel.click();
  await pause(500);
  assert.equal(await portsOpen(), false, 'and closed with it');

  // The list of sessions follows what happens elsewhere, without a reload.
  const other = await quiet(browser, { viewport: { width: 1280, height: 800 } });
  await other.goto(url);
  await other.locator('#term-list .title', { hasText: /^One$/ }).waitFor();
  const call = (method, route, body) => page.evaluate(async ([method, route, body]) => {
    const response = await fetch(route, { method, headers: { 'content-type': 'application/json', origin: location.origin }, body: body && JSON.stringify(body) });
    return response.status === 204 ? null : response.json().catch(() => null);
  }, [method, route, body]);
  await call('PATCH', `/api/terminals/${ids[0]}`, { title: 'Pushed' });
  await other.locator('#term-list .title', { hasText: /^Pushed$/ }).waitFor({ timeout: 6000 });
  const made = await call('POST', '/api/terminals', { title: 'Made elsewhere', button: undefined, cwd: '' }).catch(() => null);
  if (made?.id) {
    await other.locator('#term-list .title', { hasText: /^Made elsewhere$/ }).waitFor({ timeout: 6000 });
    await call('DELETE', `/api/terminals/${made.id}`);
    await other.locator('#term-list .title', { hasText: /^Made elsewhere$/ }).waitFor({ state: 'detached', timeout: 6000 });
  }
  await call('PATCH', `/api/terminals/${ids[0]}`, { title: 'One' });
  await other.close();

  // After a restart of the server, the terminals, the conversation and the
  // lists come back by themselves.
  const restarted = start(['-c', config]);
  server.kill('SIGTERM');
  await waitFor(async () => server.exitCode !== null, restarted, 'The old server stop');
  await waitFor(async () => (await fetch(url + '/api/me')).ok && restarted.exitCode === null, restarted, 'The new server');
  await waitFor(async () => (await page.evaluate(() => mux.kinds())).includes('sessions'), restarted, 'The page connection');
  await page.waitForFunction(() => !document.querySelector('.tab.connecting'), null, { timeout: 30000 });
  await page.locator('.tab', { hasText: 'Renamed' }).click();
  await page.locator('.view.active .chat-status', { hasText: /^Ready/ }).waitFor({ timeout: 30000 });
  await terminalOutput(ids[1], 'MUX_Two');
  await call('PATCH', `/api/terminals/${ids[1]}`, { title: 'Back' });
  await page.locator('#term-list .title', { hasText: /^Back$/ }).waitFor({ timeout: 6000 });
  assert.equal(await page.evaluate(() => window.__sockets), 2, 'one more connection after the restart');
  // A dropped connection is the same.
  await page.evaluate(() => mux.drop());
  await page.waitForFunction(() => !document.querySelector('.tab.connecting'), null, { timeout: 30000 });
  await call('PATCH', `/api/terminals/${ids[1]}`, { title: 'Again' });
  await page.locator('#term-list .title', { hasText: /^Again$/ }).waitFor({ timeout: 6000 });

  // An ended session keeps an unsent message instead of clearing it on Enter.
  await page.locator('.tab', { hasText: 'Renamed' }).click();
  await page.locator('.view.active .chat-status', { hasText: /^Ready/ }).waitFor();
  await page.locator('.view.active .chat-input').fill('crash now');
  await page.locator('.view.active .chat-input').press('Enter');
  await page.locator('.view.active .chat-status', { hasText: 'the agent crashed' }).waitFor();
  await page.locator('.view.active .chat-input').fill('keep this message');
  await page.locator('.view.active .chat-input').press('Enter');
  assert.equal(await page.locator('.view.active .chat-input').inputValue(), 'keep this message');
  assert.deepEqual(errors, []);
  console.log('PASS ACP session: conversation only, permission, answer, usage, helper, questions');
  console.log('Screenshots in', temporary);
})().catch(error => { console.error(error); process.exitCode = 1; }).finally(async () => {
  await browser?.close();
  for (const child of processes) child.kill('SIGTERM');
  try { require('node:child_process').execFileSync('pkill', ['-f', `ptyd --socket ${path.join(temporary || 'x', 'data/ptyd.sock')}`]); } catch {}
});
