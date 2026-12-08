const assert = require('node:assert/strict');
const quiet = require('./quiet.cjs');

// Runs on the smoke suite's disposable server and its existing Smoke terminal.
module.exports = async function checkLayout(browser, url) {
  const page = await quiet(browser, { viewport: { width: 1280, height: 800 } });
  const touch = await quiet(browser, { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });
  try {
    await page.goto(url);
    await page.locator('#term-list .title', { hasText: /^Smoke$/ }).click();
    await page.locator('.tab.active:not(.connecting)').waitFor();
    for (const viewport of [{ width: 960, height: 540 }, { width: 1280, height: 800 }]) {
      await page.setViewportSize(viewport);
      await page.waitForFunction(() => Math.abs(document.querySelector('#app').getBoundingClientRect().height - innerHeight) <= 1);
      assert.equal(await page.evaluate(() => document.documentElement.style.getPropertyValue('--app-h')), '', 'desktop height uses CSS, not a stored viewport measurement');
    }
    const outline = () => page.evaluate(() => getComputedStyle(document.activeElement).outlineStyle);
    await page.locator('.tab.active .t-close').click();
    await page.locator('#close-dialog[open]').waitFor();
    assert.equal(await outline(), 'none', 'opening with the pointer does not draw the initial focus ring');
    await page.keyboard.press('Tab');
    assert.notEqual(await outline(), 'none', 'keyboard navigation shows focus');
    await page.keyboard.press('Escape');
    await page.locator('#close-dialog[open]').waitFor({ state: 'detached' });
    await page.locator('.tab.active .t-close').focus();
    await page.keyboard.press('Enter');
    await page.locator('#close-dialog[open]').waitFor();
    assert.equal(await page.evaluate(() => document.activeElement.id), 'close-hide');
    assert.notEqual(await outline(), 'none', 'opening with the keyboard must show the initial focus');
    await page.keyboard.press('Alt+Shift+KeyP');
    assert.equal(await page.locator('#palette').evaluate(node => node.hidden), true, 'app shortcuts must not open the palette behind a modal dialog');
    await page.keyboard.press('Escape');
    await page.locator('#close-dialog[open]').waitFor({ state: 'detached' });
    await page.keyboard.press('Alt+Shift+KeyP');
    assert.equal(await page.locator('#palette').evaluate(node => node.hidden), false, 'app shortcuts resume after the dialog closes');
    await page.keyboard.press('Escape');
    await page.locator('.tab.active .t-close').click();
    assert.equal(await outline(), 'none', 'returning to the pointer resets the initial focus ring');
    await page.keyboard.press('Escape');

    // Model the visual viewport shrinking under a mobile keyboard. This does
    // not emulate the keyboard itself or Safari's native scrolling behavior.
    await touch.goto(url);
    await touch.waitForFunction(() => document.documentElement.style.getPropertyValue('--app-h') !== '');
    const heights = await touch.evaluate(() => {
      const viewport = window.visualViewport;
      const read = () => document.querySelector('#app').getBoundingClientRect().height;
      const original = viewport.height;
      const result = [read()];
      Object.defineProperty(viewport, 'height', { configurable: true, value: 420 });
      viewport.dispatchEvent(new Event('resize'));
      result.push(read());
      delete viewport.height;
      viewport.dispatchEvent(new Event('resize'));
      result.push(read(), original);
      return result;
    });
    assert.equal(heights[1], 420, 'touch layout follows the reduced visual viewport');
    assert.ok(Math.abs(heights[2] - heights[3]) <= 1, 'touch layout grows back after the keyboard');
    console.log('PASS desktop resize, touch viewport sizing, and close-dialog keyboard focus');
  } finally {
    await page.context().close();
    await touch.context().close();
  }
};
