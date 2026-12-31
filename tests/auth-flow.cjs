/* The session cookie leaks to other servers on 127.0.0.1 (browsers do not separate cookies by
   port), so it must be worth nothing on its own. Re-runs the 2026-11 review's exploit: another
   local app collects the cookie, then uses it without a browser. It must get the static shell and
   nothing else. Also: Splice's own window still plays media through signed URLs (a non-ASCII file
   name included), signs exactly as the server verifies, recovers an element whose URL expired,
   and a window without the page secret explains how to get in. */
const assert = require('node:assert/strict');
const {execFileSync} = require('node:child_process');
const crypto = require('node:crypto');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const {chromium} = require('playwright-core');
const {startSplice} = require('./splice-server.cjs');
const {launchChromium} = require('./browser-harness.cjs');

const root = path.resolve(__dirname, '..');
const request = (port, method, target, headers = {}, body) => new Promise((resolve, reject) => {
  const req = http.request({host: '127.0.0.1', port, method, path: target,
    headers: {Host: `127.0.0.1:${port}`, ...(body ? {'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(body)} : {}), ...headers}},
  res => { let data = ''; res.on('data', c => data += c); res.on('end', () => resolve({status: res.statusCode, body: data})); });
  req.on('error', reject);
  if (body) req.write(body);
  req.end();
});

async function main() {
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'splice-auth-flow-'));
  const env = name => ({HOME: path.join(temp, name), XDG_DATA_HOME: path.join(temp, name), SPLICE_DATA_DIR: path.join(temp, name, 'data')});
  const videos = path.join(temp, 'home', 'Videos');
  fs.mkdirSync(videos, {recursive: true});
  const privateClip = path.join(videos, 'Été — interview ü.mp4');
  execFileSync('ffmpeg', ['-nostdin', '-v', 'error', '-f', 'lavfi', '-i', 'testsrc2=s=320x180:r=25:d=6', '-c:v', 'libx264',
    '-preset', 'ultrafast', '-pix_fmt', 'yuv420p', '-g', '25', privateClip], {timeout: 60000});
  const splice = await startSplice({root, env: {...env('home'), SPLICE_MEDIA_URL_TTL: '600'}});
  const port = new URL(splice.url).port;
  // "Another local web app": a dev server, a notebook, any process listening on 127.0.0.1.
  const captured = [];
  const other = http.createServer((req, res) => {
    captured.push(req.headers.cookie || '');
    res.setHeader('Content-Type', 'text/html');
    res.end(`<!doctype html><title>other</title><script>(async () => {
      const out = {};
      try { out.fetch = (await fetch('http://127.0.0.1:${port}/api/files', {credentials: 'include'})).status; } catch (e) { out.fetch = 'blocked'; }
      try { out.noCors = (await fetch('http://127.0.0.1:${port}/', {credentials: 'include', mode: 'no-cors'})).type; } catch (e) { out.noCors = 'blocked'; }
      document.title = JSON.stringify(out); })();</script>`);
  });
  await new Promise(resolve => other.listen(0, '127.0.0.1', resolve));
  let browser;
  const report = {};
  try {
    const executablePath = [process.env.SPLICE_CHROME, '/opt/google/chrome/chrome', '/usr/bin/chromium', '/usr/bin/google-chrome',
      chromium.executablePath()].find(p => p && fs.existsSync(p));
    assert.ok(executablePath, 'Install Chromium or set SPLICE_CHROME');
    browser = await launchChromium(temp, {executablePath, args: ['--no-sandbox', '--autoplay-policy=no-user-gesture-required']});
    const context = await browser.newContext();
    const page = await context.newPage();
    page.setDefaultTimeout(20000);
    const errors = [];
    page.on('pageerror', e => errors.push(e.message));
    // Opened as a user does: no copy of the secret for other tabs (splice-server.cjs).
    await splice.open(page, {copy: false});
    const cookie = (await context.cookies(splice.url)).find(c => c.name === `splice_session_${port}`);
    assert.ok(cookie, 'the session cookie is named for the port');
    assert.equal(cookie.httpOnly, true);
    assert.equal(cookie.sameSite, 'Strict');
    report.cookie = {name: cookie.name, httpOnly: cookie.httpOnly, sameSite: cookie.sameSite};
    const secret = JSON.parse(await page.evaluate(() => sessionStorage.getItem('splice-session'))).token;
    assert.match(secret, /^[A-Za-z0-9_-]{40,}$/);
    assert.equal(await page.evaluate(() => document.documentElement.outerHTML.includes(JSON.parse(sessionStorage.getItem('splice-session')).token)), false,
      'the app page itself does not contain the secret');
    // Only this tab holds it: never localStorage, which every document of the origin shares.
    assert.equal(await page.evaluate(() => localStorage.getItem('splice-session')), null, 'the secret is not in localStorage');
    // A reload of the tab keeps the session.
    await page.reload();
    await page.evaluate(() => SpliceSession.ready);
    assert.equal(await page.evaluate(() => SpliceAuth.ready), true, 'a reload keeps the secret');
    assert.equal(await page.evaluate(async () => (await fetch('/api/ingest/settings')).status), 200);
    // A new tab of the same browser does not have it: it needs the launch link.
    const newTab = await context.newPage();
    await newTab.goto(splice.url + '/');
    await newTab.locator('#splice-auth-missing').waitFor();
    assert.equal(await newTab.evaluate(() => SpliceAuth.ready), false, 'a new tab must use the launch link');
    assert.equal(await newTab.evaluate(async () => (await fetch('/api/files?path=%2F')).status), 403);
    await newTab.close();
    report.sessionStorageOnly = {reloadKeepsIt: true, newTabNeedsLaunchLink: true};

    // The victim links a private file; Splice's own window plays it through a signed URL.
    const linked = await page.evaluate(async file => {
      const response = await fetch('/api/media/link', {method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify({paths: [file]})});
      return (await response.json()).files[0];
    }, privateClip);
    assert.ok(linked.src && !linked.error, JSON.stringify(linked));
    const played = await page.evaluate(src => new Promise(resolve => {
      const video = document.createElement('video'); video.muted = true; document.body.append(video);
      video.onloadeddata = () => resolve({width: video.videoWidth, attribute: video.getAttribute('src'), current: video.currentSrc});
      video.onerror = () => resolve({error: video.error?.message});
      video.src = src;
    }), linked.src);
    assert.equal(played.width, 320, JSON.stringify(played));
    assert.equal(played.attribute, linked.src, 'getAttribute returns the URL as the editor set it');
    assert.match(played.current, /splice-exp=\d+&splice-sig=[A-Za-z0-9_-]{43}$/);
    // The page's HMAC is the server's: recompute it here from the stored secret.
    const signed = new URL(played.current);
    const expected = crypto.createHmac('sha256', secret).update(signed.pathname + '\n' + signed.searchParams.get('splice-exp'))
      .digest('base64url');
    assert.equal(signed.searchParams.get('splice-sig'), expected);
    // An element still holding a URL whose signature expired (a long session) gets a fresh one at
    // its first failed read, and keeps its position. A second copy, so no cached bytes answer.
    const second = path.join(videos, 'second copy.mp4');
    fs.copyFileSync(privateClip, second);
    const secondSrc = await page.evaluate(async file => (await (await fetch('/api/media/link', {method: 'POST',
      headers: {'Content-Type': 'application/json'}, body: JSON.stringify({paths: [file]})})).json()).files[0].src, second);
    const recovered = await page.evaluate(src => new Promise(resolve => {
      const expired = Math.floor(Date.now() / 1000) - 30;
      const stale = src + '?splice-exp=' + expired + '&splice-sig=' + SpliceAuth.signature(new URL(src, location.href).pathname, expired);
      const video = document.createElement('video'); video.muted = true; document.body.append(video);
      video.addEventListener('loadeddata', () => resolve({stale, current: video.currentSrc, width: video.videoWidth}), {once: true});
      setTimeout(() => resolve({stale, current: video.currentSrc, stuck: video.error?.message || 'no reload'}), 10000);
      video.setAttribute('src', stale);
    }), secondSrc);
    assert.ok(!recovered.stuck, JSON.stringify(recovered));
    assert.ok(!recovered.current.endsWith(recovered.stale), 'a fresh signature');
    assert.equal(recovered.width, 320);
    report.expiredUrlRecovered = true;

    // The user visits another local app in the same browser: it receives Splice's cookie.
    const tab = await context.newPage();
    await tab.goto(`http://127.0.0.1:${other.address().port}/`);
    await tab.waitForFunction(() => document.title.startsWith('{'));
    const inBrowser = JSON.parse(await tab.title());
    assert.notEqual(inBrowser.fetch, 200, 'cross-origin fetch with the cookie is refused');
    const leaked = captured.find(value => value.includes(`splice_session_${port}=`));
    assert.ok(leaked, 'the other server received the cookie (browsers share cookies across ports)');
    report.inBrowserAttack = inBrowser;
    report.cookieReachedOtherServer = true;

    // The exploit, without a browser: the leaked cookie alone.
    const jar = {Cookie: leaked};
    const shell = await request(port, 'GET', '/', jar);
    assert.equal(shell.status, 200, 'the static shell');
    assert.equal(shell.body.includes(secret), false, 'GET / with the cookie must not reveal the page secret');
    assert.equal(/splice-token|"token"/.test(shell.body), false);
    const listing = await request(port, 'GET', '/api/files?path=' + encodeURIComponent(videos), jar);
    const download = await request(port, 'GET', linked.src, jar);
    const cache = await request(port, 'GET', '/api/media/cache', jar);
    const remove = await request(port, 'POST', '/api/media/cache/delete', jar, JSON.stringify({ids: ['0'.repeat(32)], confirm: true}));
    const link = await request(port, 'POST', '/api/media/link', jar, JSON.stringify({paths: [privateClip]}));
    // With headers a browser never sends cross-origin, too: a page token scraped from nowhere.
    const guessed = await request(port, 'GET', '/api/files?path=%2F', {...jar, 'X-Splice-Token': 'x'.repeat(43), 'Sec-Fetch-Site': 'same-origin'});
    report.exploit = {getRoot: shell.status, rootHasSecret: shell.body.includes(secret), listFolder: listing.status,
                      downloadMedia: download.status, mediaCache: cache.status, deleteMedia: remove.status,
                      linkFile: link.status, guessedToken: guessed.status};
    for (const [name, status] of Object.entries(report.exploit))
      if (!['getRoot', 'rootHasSecret'].includes(name)) assert.equal(status, 403, `${name}: ${status}`);

    // A window with the cookie but not the secret (storage cleared) explains how to get in.
    const bare = await browser.newContext();
    await bare.addCookies([cookie]);
    const lost = await bare.newPage();
    await lost.goto(splice.url + '/');
    await lost.locator('#splice-auth-missing').waitFor();
    assert.match(await lost.locator('#splice-auth-missing').innerText(), /launch link/);
    assert.deepEqual(errors, []);
    if (process.env.SPLICE_EVIDENCE_DIR) {
      fs.mkdirSync(process.env.SPLICE_EVIDENCE_DIR, {recursive: true});
      fs.writeFileSync(path.join(process.env.SPLICE_EVIDENCE_DIR, 'exploit-retest.json'), JSON.stringify(report, null, 2));
    }
    console.log('Leaked cookie alone: ' + JSON.stringify(report.exploit) + '. Signed media plays, signatures match the server, expired URLs renew.');
  } finally {
    await browser?.close();
    await splice.stop();
    other.close();
    fs.rmSync(temp, {recursive: true, force: true});
  }
}
main().catch(error => { console.error(error); process.exitCode = 1; });
