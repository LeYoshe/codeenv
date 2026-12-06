// A page that does not start the tour of the interface, which would cover what
// a check clicks. `options` are those of `browser.newContext`.
module.exports = async (browser, options) => {
  const context = await browser.newContext(options);
  await context.addInitScript(() => { try { localStorage.setItem('codeenv:tour', 'done'); } catch {} });
  return context.newPage();
};
