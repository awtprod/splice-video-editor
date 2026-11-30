/* The desktop window recovers from a renderer crash (desktop/windows/main.cjs), in real Electron.

   First the editor server itself is killed (by its PID): Electron starts a new one on the same
   port and loads the window through its launch link, and the editor reopens its draft.

   Runs the app's own main.cjs in a Linux build of the Electron that the installer bundles, under
   Xvfb, with a resources folder laid out like the installed one (app/, splice/ = this checkout,
   python/, ffmpeg/). The editor's renderer is crashed through the DevTools protocol (Page.crash).
   The window must load the editor again by itself, through a fresh one-time launch link from the
   same, still running server (no restart: same process, the session works, the API answers).
   A page that keeps dying is not reloaded for ever: the second and third crash within a minute
   reload it too, the fourth shows the "The Splice window stopped working" prompt instead (a native
   window, found with xwininfo), and its Quit (Escape) ends the app with no leftover process.

   Needs SPLICE_ELECTRON_DIST: the folder of an unpacked Linux Electron (the version in
   desktop/windows/build.py), e.g. from electron-v45.5.0-linux-x64.zip. Without it the suite says
   SKIPPED and passes. Last, a second app is started and its engine killed four times in a row:
   three restarts, then the "Splice stopped" box with a plain reason (not the HTTP access log).
   With it, it needs xwininfo and libXtst (the key press goes through XTest);
   Xvfb is used when there is no DISPLAY. */
const assert = require('node:assert/strict');
const {spawn, execFileSync} = require('node:child_process');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const {chromium} = require('playwright-core');

const root = path.resolve(__dirname, '..');
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const freePort = () => new Promise((resolve, reject) => {
  const server = net.createServer().once('error', reject).listen(0, '127.0.0.1', () => {
    const {port} = server.address();
    server.close(() => resolve(port));
  });
});

// pid -> {ppid, command} for every process, from /proc.
function processes() {
  const out = new Map();
  for (const name of fs.readdirSync('/proc')) {
    if (!/^\d+$/.test(name)) continue;
    try {
      const stat = fs.readFileSync(`/proc/${name}/stat`, 'utf8');
      const fields = stat.slice(stat.lastIndexOf(')') + 2).split(' ');
      if (fields[0] === 'Z') continue;
      out.set(Number(name), {ppid: Number(fields[1]),
        command: fs.readFileSync(`/proc/${name}/cmdline`, 'utf8').replace(/\0/g, ' ').trim()});
    } catch {}
  }
  return out;
}
function descendants(pid) {
  const all = processes(), found = [];
  const visit = parent => { for (const [child, info] of all) if (info.ppid === parent) { found.push(child); visit(child); } };
  visit(pid);
  return found;
}
const serverOf = pid => descendants(pid).find(child => /server\.py --port/.test(processes().get(child)?.command || ''));
const alive = pid => { try { process.kill(pid, 0); return true; } catch { return false; } };

// Copy the Electron build (hard links where possible) with this checkout's resources folder.
function layout(dist, temp) {
  const app = path.join(temp, 'electron');
  fs.mkdirSync(app);
  for (const entry of fs.readdirSync(dist)) {
    if (entry === 'resources') continue;
    try {
      execFileSync('cp', ['-al', path.join(dist, entry), app], {stdio: 'ignore'});
    } catch {  // another file system: a real copy
      execFileSync('cp', ['-a', path.join(dist, entry), app], {stdio: 'ignore'});
    }
  }
  const resources = path.join(app, 'resources');
  fs.mkdirSync(path.join(resources, 'app'), {recursive: true});
  fs.copyFileSync(path.join(root, 'desktop/windows/main.cjs'), path.join(resources, 'app/main.cjs'));
  fs.writeFileSync(path.join(resources, 'app/package.json'), JSON.stringify({name: 'splice', main: 'main.cjs'}));
  fs.symlinkSync(root, path.join(resources, 'splice'));
  fs.mkdirSync(path.join(resources, 'python'));
  fs.symlinkSync(execFileSync('sh', ['-c', 'command -v python3'], {encoding: 'utf8'}).trim(), path.join(resources, 'python/python3'));
  fs.mkdirSync(path.join(resources, 'ffmpeg'));
  for (const tool of ['ffmpeg', 'ffprobe'])
    fs.symlinkSync(execFileSync('sh', ['-c', `command -v ${tool}`], {encoding: 'utf8'}).trim(), path.join(resources, 'ffmpeg', tool));
  return path.join(app, 'electron');
}

async function startXvfb(temp) {
  if (process.env.DISPLAY) return {display: process.env.DISPLAY, process: null};
  const fd = path.join(temp, 'display');
  const xvfb = spawn('Xvfb', ['-displayfd', '3', '-nolisten', 'tcp', '-screen', '0', '1600x1000x24'],
    {stdio: ['ignore', 'ignore', 'ignore', fs.openSync(fd, 'w')]});
  for (let i = 0; i < 100; i++) {
    const text = fs.existsSync(fd) ? fs.readFileSync(fd, 'utf8').trim() : '';
    if (text) return {display: ':' + text, process: xvfb};
    await sleep(100);
  }
  xvfb.kill('SIGKILL');
  throw Error('Xvfb did not start');
}

async function editorPage(cdp, origin) {
  for (let i = 0; i < 150; i++) {
    let browser;
    try {
      browser = await chromium.connectOverCDP(`http://127.0.0.1:${cdp}`);
    } catch { await sleep(200); continue; }
    const page = browser.contexts().flatMap(c => c.pages()).find(p => p.url().startsWith(origin + '/') && !p.url().includes('launch='));
    if (page) {
      try {
        await page.waitForFunction(() => window.SpliceAuth?.ready === true, null, {timeout: 5000});
        return {browser, page};
      } catch {}
    }
    await sleep(200);
  }
  throw Error('the editor window never became ready');
}

// The X windows on a display, one "0x... "title": ..." line each.
function xwindows(display) {
  const out = execFileSync('xwininfo', ['-root', '-tree', '-display', display], {encoding: 'utf8'});
  return out.split('\n').filter(line => /^\s+0x[0-9a-f]+ /.test(line)).map(line => line.trim());
}
// Focus an X window and press a key in it, through XTest (ctypes: no xdotool needed).
const XKEY = `import ctypes, sys, time
display, window, keysym = sys.argv[1], int(sys.argv[2], 16), sys.argv[3]
x11, xtest = ctypes.CDLL('libX11.so.6'), ctypes.CDLL('libXtst.so.6')
x11.XOpenDisplay.restype = ctypes.c_void_p; x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
x11.XSetInputFocus.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_ulong]
x11.XRaiseWindow.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
x11.XStringToKeysym.restype = ctypes.c_ulong; x11.XStringToKeysym.argtypes = [ctypes.c_char_p]
x11.XKeysymToKeycode.restype = ctypes.c_ubyte; x11.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
x11.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]
xtest.XTestFakeKeyEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
d = x11.XOpenDisplay(display.encode())
assert d, 'no display'
x11.XRaiseWindow(d, window); x11.XSetInputFocus(d, window, 1, 0); x11.XSync(d, 0); time.sleep(.3)
code = x11.XKeysymToKeycode(d, x11.XStringToKeysym(keysym.encode()))
xtest.XTestFakeKeyEvent(d, code, 1, 0); xtest.XTestFakeKeyEvent(d, code, 0, 0); x11.XSync(d, 0)
`;
const pressKey = (display, window, key) => execFileSync('python3', ['-c', XKEY, display, window, key], {timeout: 10000});
async function crash(page) {
  const devtools = await page.context().newCDPSession(page);
  await Promise.race([devtools.send('Page.crash').catch(() => {}), sleep(3000)]);
}

const session = page => page.evaluate(async () => ({ready: SpliceAuth.ready, files: (await fetch('/api/files?path=' + encodeURIComponent('/tmp'))).status,
  local: localStorage.getItem('splice-session'), stored: !!sessionStorage.getItem('splice-session')}));

async function main() {
  const dist = process.env.SPLICE_ELECTRON_DIST;
  if (!dist || !fs.existsSync(path.join(dist, 'electron'))) {
    console.log('SKIPPED: set SPLICE_ELECTRON_DIST to an unpacked Linux Electron to run the renderer-crash test.');
    return;
  }
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'splice-electron-crash-'));
  const started = [];
  let electron;
  try {
    const binary = layout(dist, temp);
    const x = await startXvfb(temp);
    if (x.process) started.push(x.process.pid);
    const [port, cdp] = [await freePort(), await freePort()];
    const origin = `http://127.0.0.1:${port}`;
    const data = path.join(temp, 'data');
    electron = spawn(binary, ['--no-sandbox', '--disable-gpu', `--remote-debugging-port=${cdp}`], {
      env: {...process.env, DISPLAY: x.display, SPLICE_PORT: String(port), SPLICE_DATA_DIR: data, HOME: temp},
      stdio: ['ignore', fs.openSync(path.join(temp, 'electron.log'), 'w'), fs.openSync(path.join(temp, 'electron.err'), 'w')]});
    started.push(electron.pid);
    let {page} = await editorPage(cdp, origin);
    const before = await session(page);
    assert.deepEqual(before, {ready: true, files: 200, local: null, stored: true});
    const first = serverOf(electron.pid);
    assert.ok(first, 'no editor server under Electron');

    // The editor server dies (killed by its PID): Electron starts it again on the same port and
    // loads the window through its new launch link; the editor reopens the draft.
    await page.evaluate(() => { Editor.select(Editor.get().project.clips[0].id); Editor.seek(2); Editor.split(); });
    const clips = await page.evaluate(() => Editor.get().project.clips.length);
    await page.waitForFunction(() => /Draft saved locally/.test(document.getElementById('session-status')?.textContent || ''), null, {timeout: 10000});
    process.kill(first, 'SIGKILL');
    const killed = Date.now();
    await page.waitForSelector('.engine-banner', {timeout: 10000}).catch(() => {});  // the page may already be reloading
    let server;
    for (let i = 0; i < 150 && !server; i++) { await sleep(200); server = serverOf(electron.pid); if (server === first) server = undefined; }
    assert.ok(server && !alive(first), 'Electron did not start a new editor server');
    ({page} = await editorPage(cdp, origin));
    await page.waitForFunction(count => window.SpliceSession && Editor.get().project.clips.length === count, clips, {timeout: 20000});
    const restartedMs = Date.now() - killed;
    assert.deepEqual(await session(page), {ready: true, files: 200, local: null, stored: true}, 'no session after the engine restart');
    assert.equal(await page.evaluate(() => Editor.editBlocked()), null);

    // Crash the renderer.
    await crash(page);
    const crashed = Date.now();
    ({page} = await editorPage(cdp, origin));
    const recoveredMs = Date.now() - crashed;
    const after = await session(page);
    assert.deepEqual(after, {ready: true, files: 200, local: null, stored: true}, 'the reloaded window has no session');
    assert.equal(serverOf(electron.pid), server, 'the server was restarted instead of kept');
    assert.ok(alive(server));

    // A crash loop: the second and third crash within a minute reload the window too ...
    for (const count of [2, 3]) {
      await crash(page);
      ({page} = await editorPage(cdp, origin));
      assert.equal(serverOf(electron.pid), server, `crash ${count}: the server was restarted`);
    }
    // ... the fourth shows the prompt instead of reloading again.
    const windowsBefore = xwindows(x.display);
    await crash(page);
    let prompt;
    for (let i = 0; i < 75 && !prompt; i++) {
      await sleep(200);
      prompt = xwindows(x.display).find(line => !windowsBefore.includes(line) && /"Splice"/.test(line));
    }
    assert.ok(prompt, `crash 4 within a minute showed no prompt; new windows: ${JSON.stringify(
      xwindows(x.display).filter(line => !windowsBefore.includes(line)))}`);
    assert.ok(alive(server), 'the server stopped with the window');

    // Quit (Escape: the prompt's cancel button): Electron closes the server's pipe and the server
    // exits; nothing is left behind.
    const tree = [electron.pid, ...descendants(electron.pid)];
    pressKey(x.display, prompt.split(' ')[0], 'Escape');
    for (let i = 0; i < 100 && tree.some(alive); i++) await sleep(100);
    const left = tree.filter(alive);
    assert.deepEqual(left, [], 'processes outlived the app: ' + left.map(pid => processes().get(pid)?.command).join(' | '));
    console.log(`Electron: a killed editor server was restarted and the window reconnected with its draft in ${restartedMs} ms; ` +
      `the window recovered from a renderer crash in ${recoveredMs} ms through a fresh launch link, ` +
      'with the same editor server and a working session; the fourth crash in a minute showed the prompt instead, ' +
      'and its Quit left no process.');

    // The engine restart limit: at most three restarts in five minutes. Kill the server four
    // times in a row: the first three come back with the draft, the fourth shows "Splice stopped"
    // with a plain reason (no HTTP access log) and, once dismissed, the app quits leaving nothing.
    const [port2, cdp2] = [await freePort(), await freePort()];
    const origin2 = `http://127.0.0.1:${port2}`;
    const log2 = path.join(temp, 'electron2.err');
    electron = spawn(binary, ['--no-sandbox', '--disable-gpu', `--remote-debugging-port=${cdp2}`], {
      env: {...process.env, DISPLAY: x.display, SPLICE_PORT: String(port2), SPLICE_DATA_DIR: path.join(temp, 'data2'), HOME: temp},
      stdio: ['ignore', fs.openSync(path.join(temp, 'electron2.log'), 'w'), fs.openSync(log2, 'w')]});
    started.push(electron.pid);
    ({page} = await editorPage(cdp2, origin2));
    let tree2 = [];
    for (let kill = 1; kill <= 4; kill++) {
      await page.evaluate(() => SpliceSession.ready);
      await page.evaluate(() => { const clip = Editor.get().project.clips.find(c => c.type === 'video' && c.duration > .5);
        Editor.select(clip.id); Editor.seek(clip.start + clip.duration / 2); Editor.split(); });
      const count = await page.evaluate(() => Editor.get().project.clips.length);
      await page.waitForFunction(() => /Draft saved locally/.test(document.getElementById('session-status')?.textContent || ''), null, {timeout: 30000});
      const engine = serverOf(electron.pid);
      tree2 = [...new Set([...tree2, electron.pid, ...descendants(electron.pid)])];
      await page.evaluate(() => { window.__beforeKill = true; });
      const windowsBefore = xwindows(x.display);
      process.kill(engine, 'SIGKILL');
      let next;
      for (let i = 0; i < 50 && !next; i++) { await sleep(200); next = serverOf(electron.pid); if (next === engine) next = undefined; }
      if (kill <= 3) {
        assert.ok(next, `restart ${kill}: no new editor server`);
        let fresh = false;
        for (let i = 0; i < 100 && !fresh; i++) {
          ({page} = await editorPage(cdp2, origin2));
          fresh = await page.evaluate(() => !window.__beforeKill && !!window.SpliceSession).catch(() => false);
          if (!fresh) await sleep(300);
        }
        await page.waitForFunction(clips => window.SpliceSession && Editor.get().project.clips.length === clips, count, {timeout: 30000});
        assert.equal(await page.evaluate(() => Editor.editBlocked()), null, `restart ${kill}: editing works`);
        continue;
      }
      assert.ok(!next, 'the fourth stop within five minutes is not restarted');
      let box;
      for (let i = 0; i < 75 && !box; i++) {
        await sleep(200);
        // Linux shows the error box titled "Error" (Windows: "Splice stopped").
        box = xwindows(x.display).find(line => !windowsBefore.includes(line) && /"Splice stopped"|"Error"/.test(line));
      }
      assert.ok(box, `no "Splice stopped" box; new windows: ${JSON.stringify(xwindows(x.display).filter(line => !windowsBefore.includes(line)))}`);
      const said = fs.readFileSync(log2, 'utf8');
      assert.match(said, /Splice: Splice’s engine stopped 4 times within five minutes, so Splice is closing instead of starting it again\. Your draft is saved/);
      assert.match(said, /The editor server stopped: it was stopped \(SIGKILL\)\./);
      const boxLine = said.split('\n').find(line => /stopped 4 times/.test(line));
      assert.doesNotMatch(boxLine, / - - \[|HTTP\/1\.1"/, 'the reason is not the HTTP access log');
      pressKey(x.display, box.split(' ')[0], 'Return');
      for (let i = 0; i < 100 && tree2.some(alive); i++) await sleep(100);
      assert.deepEqual(tree2.filter(alive), [], 'processes outlived the app after the restart limit');
    }
    console.log('Electron: three engine stops in a row were each restarted with the draft; the fourth within five minutes ' +
      'showed "Splice stopped" with a plain reason and quit with no process left.');
  } finally {
    for (const pid of [...(electron ? descendants(electron.pid) : []), ...started.reverse()]) {
      try { process.kill(pid, 'SIGKILL'); } catch {}
    }
    fs.rmSync(temp, {recursive: true, force: true});
  }
}

main().then(() => process.exit(process.exitCode || 0), error => { console.error(error); process.exit(1); });
