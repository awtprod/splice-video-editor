/* A page on another 127.0.0.1 port (the threat server.py describes: browsers share 127.0.0.1's
   cookies across ports) frames the signed-in editor through every spelling of the app page and of
   its files, invisibly, in the victim's own browser. It must get no working editor and no API
   access: every response refuses to be framed (X-Frame-Options and frame-ancestors), no alias of
   the app page exists, and the page secret is in the launch tab's sessionStorage only, so even a
   frame that did load would have no secret.

   Twice: in Chromium as Playwright launches it, and in Chrome started by hand with no Playwright
   flags (its default storage partitioning), driven over the DevTools protocol. */
const assert = require('node:assert/strict');
const {spawn} = require('node:child_process');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const {chromium} = require('playwright-core');
const {startSplice} = require('./splice-server.cjs');
const {launchChromium} = require('./browser-harness.cjs');

const root = path.resolve(__dirname, '..');
const TARGETS = ['/', '/index.html', '/%2Findex.html', '/%2F%2Findex.html', '//index.html', '/index.html/', '/./index.html',
  '/assets/../index.html', '/assets/%2e%2e/index.html', '/INDEX.HTML', '/Index.html', '/index.html%2F', '/assets%2F..%2Findex.html',
  '/%5Cindex.html', '/splice-auth.js', '/assets/icon.svg', '/missing.html', '/api/files?path=%2Fetc'];
const delay = ms => new Promise(resolve => setTimeout(resolve, ms));

async function attack(browser, context, splice, evilPort, label) {
  const results = {};
  for (const target of TARGETS) {
    const tab = await context.newPage();
    await tab.goto(`http://127.0.0.1:${evilPort}/?t=${encodeURIComponent(target)}`);
    await tab.waitForFunction(() => document.getElementById('f')?.dataset.loaded === '1', null, {timeout: 10000}).catch(() => {});
    await delay(800);
    const result = {target};
    for (const frame of tab.frames().filter(frame => frame !== tab.mainFrame())) {
      // A frame the browser refused keeps an error page: no Splice-origin document, nothing to run.
      let origin = null;
      try { origin = await frame.evaluate(() => location.origin); } catch (error) { result.blocked = String(error).slice(0, 80); }
      result.frameOrigin = origin;
      if (origin !== splice.url) continue;
      result.framedDocument = true;
      result.ready = await frame.evaluate(() => !!window.SpliceAuth?.ready).catch(() => null);
      result.editor = await frame.evaluate(() => !!window.Editor?.get?.()?.project).catch(() => null);
      result.api = await frame.evaluate(async () => (await fetch('/api/files?path=%2Fetc')).status).catch(error => String(error));
      result.secretInFrame = await frame.evaluate(() => !!(sessionStorage.getItem('splice-session') || localStorage.getItem('splice-session'))).catch(() => null);
    }
    results[target] = result;
    await tab.close();
  }
  for (const [target, result] of Object.entries(results)) {
    assert.notEqual(result.ready, true, `${label}: the framed ${target} holds the page secret: ${JSON.stringify(result)}`);
    assert.notEqual(result.editor, true, `${label}: the framed ${target} runs the editor: ${JSON.stringify(result)}`);
    assert.notEqual(result.api, 200, `${label}: the framed ${target} reached the API: ${JSON.stringify(result)}`);
    assert.notEqual(result.secretInFrame, true, `${label}: the framed ${target} can read the secret: ${JSON.stringify(result)}`);
    assert.notEqual(result.framedDocument, true, `${label}: ${target} was framed at all: ${JSON.stringify(result)}`);
  }
  return results;
}

async function victim(context, splice, options) {
  const page = await context.newPage();
  await splice.open(page, options);
  assert.equal(await page.evaluate(() => SpliceAuth.ready), true);
  await page.evaluate(() => SpliceSession.newProject({name: 'Victim', width: 640, height: 360, fps: 25}));
  return page;
}

// Chrome's temporary files inside the profile folder, which the suite removes (Chrome's singleton
// socket path has to stay short, as in browser-harness.launchChromium).
function chromeEnv(profile) {
  const chromeTemp = path.join(profile, 'tmp');
  fs.mkdirSync(chromeTemp, {recursive: true});
  return chromeTemp.length <= 64 ? {...process.env, TMPDIR: chromeTemp} : process.env;
}
async function plainChrome(executablePath, profile) {
  const file = path.join(profile, 'DevToolsActivePort');
  const chrome = spawn(executablePath, ['--headless=new', '--no-sandbox', '--no-first-run', '--disable-sync',
    '--remote-debugging-port=0', '--user-data-dir=' + profile, 'about:blank'], {stdio: 'ignore', env: chromeEnv(profile)});
  for (let i = 0; i < 100 && !fs.existsSync(file); i++) await delay(100);
  assert.ok(fs.existsSync(file), 'Chrome did not open its DevTools port');
  const [port] = fs.readFileSync(file, 'utf8').split('\n');
  const browser = await chromium.connectOverCDP('http://127.0.0.1:' + port, {timeout: 10000});
  return {browser, chrome};
}

async function main() {
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'splice-frame-attack-'));
  const evil = http.createServer((request, response) => {
    const target = new URL(request.url, 'http://x').searchParams.get('t') || '/';
    response.setHeader('Content-Type', 'text/html');
    response.end(`<!doctype html><title>Win a prize</title><h1>Click the button to claim your prize</h1>
      <iframe id=f src="http://127.0.0.1:${splicePort}${target}" onload="this.dataset.loaded='1'" width=1200 height=800
        style="opacity:.0001;position:absolute;top:0;left:0"></iframe>`);
  });
  let splicePort, browser, plain;
  const splices = [];
  try {
    const executablePath = [process.env.SPLICE_CHROME, '/opt/google/chrome/chrome', '/usr/bin/chromium', '/usr/bin/google-chrome',
      chromium.executablePath()].find(p => p && fs.existsSync(p));
    assert.ok(executablePath, 'Install Chromium or set SPLICE_CHROME');
    await new Promise(resolve => evil.listen(0, '127.0.0.1', resolve));
    const evilPort = evil.address().port;
    const report = {};

    // 1. Chromium as Playwright launches it.
    let splice = await startSplice({root, env: {HOME: temp, XDG_DATA_HOME: temp, SPLICE_DATA_DIR: path.join(temp, 'data-a')}});
    splices.push(splice);
    splicePort = new URL(splice.url).port;
    // Chrome's temporary files go in the suite's own folder, removed when it ends (browser-harness.cjs).
    browser = await launchChromium(temp, {executablePath, args: ['--no-sandbox']});
    const context = await browser.newContext();
    const errors = [];
    const page = await victim(context, splice, {copy: false});
    page.on('pageerror', error => errors.push(error.message));
    report.playwright = await attack(browser, context, splice, evilPort, 'Playwright Chromium');
    // The victim's own tab still works: the attack did not need to break anything to fail.
    assert.equal(await page.evaluate(async () => (await fetch('/api/ingest/settings')).status), 200);
    assert.deepEqual(errors, []);
    await browser.close();
    browser = null;
    await splice.stop();

    // 2. Chrome with its own defaults (no Playwright flags such as disabled storage partitioning).
    splice = await startSplice({root, env: {HOME: temp, XDG_DATA_HOME: temp, SPLICE_DATA_DIR: path.join(temp, 'data-b')}});
    splices.push(splice);
    splicePort = new URL(splice.url).port;
    const profile = fs.mkdtempSync(path.join(temp, 'profile-'));
    plain = await plainChrome(executablePath, profile);
    const plainContext = plain.browser.contexts()[0];
    await victim(plainContext, splice, {copy: false});
    report.plainChrome = await attack(plain.browser, plainContext, splice, evilPort, 'plain Chrome');

    if (process.env.SPLICE_EVIDENCE_DIR) {
      fs.mkdirSync(process.env.SPLICE_EVIDENCE_DIR, {recursive: true});
      fs.writeFileSync(path.join(process.env.SPLICE_EVIDENCE_DIR, 'frame-attack.json'), JSON.stringify(report, null, 2));
    }
    console.log(`A page on another local port framed ${TARGETS.length} spellings of the app and its files in two browsers: ` +
      'no frame loaded a Splice document, none held the secret or reached the API.');
  } finally {
    await browser?.close().catch(() => {});
    if (plain) {
      await plain.browser.close().catch(() => {});
      plain.chrome.kill('SIGKILL');
      await new Promise(resolve => plain.chrome.exitCode !== null || plain.chrome.signalCode ? resolve() : plain.chrome.once('exit', resolve));
    }
    for (const splice of splices) await splice.stop();
    evil.close();
    fs.rmSync(temp, {recursive: true, force: true, maxRetries: 5, retryDelay: 100});
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
