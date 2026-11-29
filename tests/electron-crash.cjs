/* The desktop window recovers from a renderer crash (desktop/windows/main.cjs), in real Electron.

   Runs the app's own main.cjs in a Linux build of the Electron that the installer bundles, under
   Xvfb, with a resources folder laid out like the installed one (app/, splice/ = this checkout,
   python/, ffmpeg/). The editor's renderer is crashed through the DevTools protocol (Page.crash).
   The window must load the editor again by itself, through a fresh one-time launch link from the
   same, still running server (no restart: same process, the session works, the API answers), and
   no leftover process may remain after the app quits.

   Needs SPLICE_ELECTRON_DIST: the folder of an unpacked Linux Electron (the version in
   desktop/windows/build.py), e.g. from electron-v45.5.0-linux-x64.zip. Without it the suite says
   SKIPPED and passes. Xvfb is used when there is no DISPLAY. */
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
    const server = serverOf(electron.pid);
    assert.ok(server, 'no editor server under Electron');

    // Crash the renderer.
    const devtools = await page.context().newCDPSession(page);
    await Promise.race([devtools.send('Page.crash').catch(() => {}), sleep(3000)]);
    const crashed = Date.now();
    ({page} = await editorPage(cdp, origin));
    const recoveredMs = Date.now() - crashed;
    const after = await session(page);
    assert.deepEqual(after, {ready: true, files: 200, local: null, stored: true}, 'the reloaded window has no session');
    assert.equal(serverOf(electron.pid), server, 'the server was restarted instead of kept');
    assert.ok(alive(server));

    // Quit: Electron closes the server's pipe and the server exits; nothing is left behind.
    const tree = [electron.pid, ...descendants(electron.pid)];
    electron.kill('SIGTERM');
    for (let i = 0; i < 100 && tree.some(alive); i++) await sleep(100);
    const left = tree.filter(alive);
    assert.deepEqual(left, [], 'processes outlived the app: ' + left.map(pid => processes().get(pid)?.command).join(' | '));
    console.log(`Electron: the window recovered from a renderer crash in ${recoveredMs} ms through a fresh launch link, ` +
      'with the same editor server and a working session; quitting left no process.');
  } finally {
    for (const pid of [...(electron ? descendants(electron.pid) : []), ...started.reverse()]) {
      try { process.kill(pid, 'SIGKILL'); } catch {}
    }
    fs.rmSync(temp, {recursive: true, force: true});
  }
}

main().then(() => process.exit(process.exitCode || 0), error => { console.error(error); process.exit(1); });
