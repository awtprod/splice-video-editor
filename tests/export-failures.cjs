/* Real export failures through the Export dialog say what happened in plain words.
 *
 * Nothing here is a sample string: each failure is made for real and the dialog's message read back.
 * 1. FFmpeg killed by its PID in the middle of a ProRes render ("FFmpeg render failed" with an
 *    empty stderr tail): the dialog says the encoder stopped, with the exit signal behind Details.
 * 2. The file-size limit (`ulimit -f` on the server, so FFmpeg dies of SIGXFSZ): "too large".
 * 3. A read-only scratch folder (SPLICE_TEMP_DIR chmod 555 after start): the permission class, and
 *    no raw JSON or full path in the plain message (the path is behind Details).
 * A full disk (ENOSPC) is checked in tests/test_ffmpeg_failures.py by writing to /dev/full: a tiny
 * tmpfs needs mount rights this suite does not assume.
 * Every server started here is stopped by its own PID and checked gone; FFmpeg is killed by PID. */
const assert = require('node:assert/strict');
const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');
const {execFileSync} = require('node:child_process');
const {chromium} = require('playwright-core');
const {startSplice} = require('./splice-server.cjs');
const {root, launchChromium, ffmpeg} = require('./browser-harness.cjs');

const evidence = process.env.SPLICE_EVIDENCE_DIR;
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const alive = pid => { try { process.kill(pid, 0); return true; } catch { return false; } };
const freePort = async () => {
  for (;;) {
    const port = await new Promise((resolve, reject) => {
      const server = net.createServer().once('error', reject).listen(0, '127.0.0.1', () => {
        const {port} = server.address(); server.close(() => resolve(port));
      });
    });
    if (port !== 47834) return port;
  }
};
// Every FFmpeg below the server (PID, command name), walking the process tree.
function ffmpegUnder(pid) {
  const found = [];
  const walk = parent => {
    let lines = [];
    try { lines = execFileSync('ps', ['-o', 'pid=,comm=', '--ppid', String(parent)]).toString().trim().split('\n').filter(Boolean); } catch {}
    for (const line of lines) {
      const [child, comm] = line.trim().split(/\s+/);
      if (comm === 'ffmpeg') found.push(Number(child));
      walk(child);
    }
  };
  walk(pid);
  return found;
}
// Plain text that must never reach the user outside Details.
const LEAK = /\/home\/|\/var\/|\/tmp\/|[A-Z]:\\|Errno|Traceback|\{"error"|FFmpeg render failed/;

async function main() {
  if (process.platform !== 'linux') { console.log('Skipped: uses ps, chmod and ulimit.'); return; }
  const temp = fs.mkdtempSync(path.join(process.env.SPLICE_TEST_SCRATCH || os.tmpdir(), 'splice-exportfail-'));
  const servers = [];
  let browser = null;
  try {
    const executablePath = [process.env.SPLICE_CHROME, '/opt/google/chrome/chrome', '/usr/bin/chromium',
      '/usr/bin/google-chrome', chromium.executablePath()].find(file => file && fs.existsSync(file));
    browser = await launchChromium(temp, {executablePath, args: ['--no-sandbox']});
    const clip = path.join(temp, 'clip.mp4');
    ffmpeg(['-f', 'lavfi', '-i', 'testsrc2=s=1280x720:r=25:d=40', '-f', 'lavfi', '-i', 'sine=frequency=400:sample_rate=48000:duration=40',
      '-c:v', 'libx264', '-preset', 'ultrafast', '-pix_fmt', 'yuv420p', '-c:a', 'aac', '-shortest', clip]);

    async function session(name, env = {}) {
      const home = path.join(temp, name);
      fs.mkdirSync(home, {recursive: true});
      const server = await startSplice({root, env: {HOME: home, XDG_DATA_HOME: home, ...env}, port: await freePort()});
      servers.push(server);
      const context = await browser.newContext({viewport: {width: 1440, height: 900}});
      const page = await context.newPage();
      page.setDefaultTimeout(30000);
      const errors = [];
      page.on('pageerror', error => errors.push(error.message));
      page.on('dialog', dialog => dialog.accept());
      await server.open(page, {copy: false});
      await page.evaluate(() => SpliceSession.newProject({name: 'Errors', width: 1280, height: 720, fps: 25}));
      await page.evaluate(file => Editor.addMedia([{name: 'clip.mp4', splicePath: file, webkitRelativePath: ''}]), clip);
      await page.waitForFunction(() => Editor.get().project.media.some(item => item.name === 'clip.mp4' && item.duration > 1), null, {timeout: 60000});
      await page.evaluate(() => {
        const item = Editor.get().project.media[0];
        Editor.editProject(project => { project.clips = [{id: 'c', mediaId: item.id, type: 'video', track: 1, start: 0, duration: 38, in: 1,
          color: {}, volume: 100, transition: 'none', title: '', embeddedAudio: true}]; });
      });
      return {server, page, errors, context};
    }
    const dialog = '.studio-dialog[data-dialog=export]';
    async function startExport(page, codec) {
      await page.evaluate(() => SpliceDialogs.exportVideo());
      await page.locator(`${dialog} [name=codec]`).selectOption(codec);
      await page.locator(`${dialog} [type=submit]`).click();
    }
    async function exportError(page) {
      const node = page.locator(`${dialog} .render-state .friendly-error`);
      await node.waitFor({timeout: 180000});
      return node.evaluate(box => ({kind: box.dataset.errorKind || '', text: box.querySelector('.friendly-message').textContent,
        advice: box.querySelector('.friendly-advice')?.textContent || '', detail: box.querySelector('details pre')?.textContent || ''}));
    }
    const plain = (label, shown) => {
      assert.ok(!LEAK.test(shown.text + ' ' + shown.advice), `${label}: plain message leaks raw text: ${JSON.stringify(shown)}`);
      assert.ok(shown.advice, `${label}: advice`);
    };
    async function capture(page, name) {
      if (!evidence) return;
      fs.mkdirSync(evidence, {recursive: true});
      await page.locator(`${dialog} .render-state summary`).click().catch(() => {});
      await page.screenshot({path: path.join(evidence, `${name}.png`)});
    }

    // 1. FFmpeg killed by PID mid-render.
    {
      const {server, page, errors, context} = await session('killed');
      await startExport(page, 'prores');
      let killed = [];
      for (let i = 0; i < 480 && !killed.length; i++) {
        await sleep(250);
        const status = await page.locator(`${dialog} .render-state`).textContent();
        if (/Rendering/.test(status) && ffmpegUnder(server.process.pid).length) {
          await sleep(1500);
          killed = ffmpegUnder(server.process.pid);
          for (const pid of killed) process.kill(pid, 'SIGKILL');
        }
      }
      assert.ok(killed.length, 'an FFmpeg ran under the server');
      const shown = await exportError(page);
      assert.equal(shown.kind, 'stopped', JSON.stringify(shown));
      assert.equal(shown.text, 'The export failed: the encoder stopped before it finished.');
      assert.match(shown.detail, /signal 9|SIGKILL/, 'Details hold the signal');
      plain('killed', shown);
      await capture(page, 'export-ffmpeg-killed');
      assert.deepEqual(errors, []);
      await context.close();
      console.log(`FFmpeg ${killed.join(', ')} killed mid-render: "${shown.text}" (Details: ${shown.detail.slice(0, 90)})`);
    }

    // 2. The file-size limit: the server (and so FFmpeg) runs under `ulimit -f`.
    {
      const wrap = path.join(temp, 'wrap');
      fs.mkdirSync(wrap);
      const python = execFileSync('sh', ['-c', 'command -v python3']).toString().trim();
      fs.writeFileSync(path.join(wrap, 'python3'), `#!/bin/sh\nulimit -f 3000\nexec ${JSON.stringify(python)} "$@"\n`);
      fs.chmodSync(path.join(wrap, 'python3'), 0o755);
      const {page, errors, context} = await session('limit', {PATH: wrap + path.delimiter + process.env.PATH});
      await startExport(page, 'prores');
      const shown = await exportError(page);
      assert.equal(shown.kind, 'file-too-large', JSON.stringify(shown));
      assert.match(shown.text, /^The export failed: the file grew larger than/);
      assert.match(shown.detail, /SIGXFSZ|file size limit|File too large/);
      plain('size limit', shown);
      await capture(page, 'export-file-size-limit');
      assert.deepEqual(errors, []);
      await context.close();
      console.log(`File-size limit: "${shown.text}" (Details: ${shown.detail.slice(0, 90)})`);
    }

    // 3. A scratch folder that became read-only.
    if (process.getuid?.() !== 0) {
      const scratch = path.join(temp, 'ro-scratch');
      fs.mkdirSync(scratch);
      const {page, errors, context} = await session('readonly', {SPLICE_TEMP_DIR: scratch});
      fs.chmodSync(scratch, 0o555);
      try {
        await startExport(page, 'h264');
        const shown = await exportError(page);
        assert.equal(shown.kind, 'permission', JSON.stringify(shown));
        assert.ok(!shown.text.includes('ro-scratch') && !shown.text.includes('{'), shown.text);
        assert.ok(shown.detail.includes(scratch), 'the folder is named behind Details');
        assert.ok(!shown.detail.startsWith('{'), 'Details hold the message, not the JSON body');
        plain('read-only scratch', shown);
        await capture(page, 'export-readonly-scratch');
        assert.deepEqual(errors, []);
        console.log(`Read-only scratch: "${shown.text}"`);
      } finally { fs.chmodSync(scratch, 0o755); }
      await context.close();
    }
  } finally {
    await browser?.close().catch(() => {});
    for (const server of servers) {
      const pid = server.process.pid;
      await server.stop().catch(() => {});
      if (alive(pid)) { try { process.kill(pid, 'SIGKILL'); } catch {} }
      for (let i = 0; i < 50 && alive(pid); i++) await sleep(100);
      assert.ok(!alive(pid), `server ${pid} is gone`);
    }
    fs.rmSync(temp, {recursive: true, force: true});
  }
}

main().then(() => console.log('Export failures: plain messages for a killed FFmpeg, the file-size limit and a read-only scratch folder.'),
  error => { console.error(error); process.exitCode = 1; });
