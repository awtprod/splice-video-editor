const assert = require('node:assert/strict')
const { execFileSync } = require('node:child_process')
const { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, writeFileSync } = require('node:fs')
const { tmpdir } = require('node:os')
const path = require('node:path')
const { _electron: electron } = require('playwright-core')

// Checks the installed Windows app. SPLICE_INSTALLED_APP points it at another
// staged copy (a Linux Electron build of the same shell, for local runs), and
// SPLICE_EXECUTABLE at the Electron binary to drive (CI: a copy of Splice.exe
// whose inspector fuse is back on, since Playwright needs it).
//
//   node tests/windows-installer.cjs               project round trip, exports, draft restore
//   node tests/windows-installer.cjs --user-path   a RAW decoder on the user's PATH is found, and
//                                                  the bundled FFmpeg is still the one used
const windows = process.platform === 'win32'
const installed = process.env.SPLICE_INSTALLED_APP ||
  path.join(process.env.LOCALAPPDATA || '', 'Programs', 'Splice', 'Application')
const executable = process.env.SPLICE_EXECUTABLE || path.join(installed, windows ? 'Splice.exe' : 'Splice')
const ffprobe = path.join(installed, 'resources', 'ffmpeg', windows ? 'ffprobe.exe' : 'ffprobe')
const proof = path.resolve(process.env.SPLICE_INSTALLER_PROOF || 'artifacts/installer-proof')
const workspace = mkdtempSync(path.join(tmpdir(), 'splice-installer-'))
const native = path.join(proof, 'Windows Installer.prproj')
const rendered = path.join(proof, 'Windows Installer.mp4')

async function windowForEditor(userFolders = []) {
  // Launch with only system directories on PATH (and the given folders before them) to
  // exercise the bundled runtimes. On Windows the folders are quoted and followed by a blank
  // entry, as users' PATHs often are.
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => key.toLowerCase() !== 'path'))
  const systemPath = windows
    ? { Path: [...userFolders.map(folder => `"${folder}"`), '', path.join(process.env.SystemRoot, 'System32')].join(';') }
    : { PATH: [...userFolders, '/usr/bin', '/bin'].join(':') }
  const app = await electron.launch({
    executablePath: executable,
    args: [`--user-data-dir=${path.join(workspace, 'profile')}`, ...(windows ? [] : ['--no-sandbox'])],
    env: { ...env, ...systemPath, SPLICE_DATA_DIR: path.join(workspace, 'media'), SPLICE_TEST_TRACE: '1' },
    timeout: 30000
  })
  // Anything failing before the window is handed back closes the app here, so the
  // run ends with the error instead of waiting on an Electron left open.
  let page
  try {
    app.on('console', message => { if (message.type() === 'error') console.error(message.text()) })
    page = await app.firstWindow()
    page.setDefaultTimeout(20000)
    // The server refuses a window that did not arrive through the one-time launch link,
    // so a launcher that loses the token fails here at once, not on a timeout.
    const refusal = 'Open Splice from its launch link'
    await page.waitForFunction(text => !!window.SpliceSession || document.body?.textContent.includes(text), refusal)
    const refused = await page.evaluate(text => !window.SpliceSession && document.body.textContent.includes(text), refusal)
    assert.ok(!refused, `The editor server refused the launcher's window (${page.url()}): the launch link did not reach it.`)
    await page.evaluate(() => SpliceSession.ready)
    page.on('pageerror', error => console.error(error))
    await app.evaluate(({session}, directory) => {
      const { join } = process.getBuiltinModule('path')
      session.defaultSession.on('will-download', (event, item) => {
        const ext = item.getFilename().endsWith('.prproj') ? 'prproj' : 'mp4'
        item.setSavePath(join(directory, `Windows Installer.${ext}`))
      })
    }, proof)
    await page.evaluate(() => { window.showSaveFilePicker = undefined })
  } catch (error) {
    await app.close().catch(() => {})
    throw error
  }
  return { app, page }
}

async function waitForFile(file) {
  for (let attempt = 0; attempt < 250; attempt++) {
    if (existsSync(file) && !existsSync(file + '.crdownload')) return
    await new Promise(resolve => setTimeout(resolve, 100))
  }
  throw new Error(`Download did not complete: ${file}`)
}

async function main() {
  mkdirSync(proof, { recursive: true })
  let { app, page } = await windowForEditor()
  // The page secret is in this window's sessionStorage only (never localStorage), and a reload of
  // the desktop window keeps it.
  try {
    const stored = await page.evaluate(() => ({ session: !!sessionStorage.getItem('splice-session'), local: localStorage.getItem('splice-session') }))
    assert.deepEqual(stored, { session: true, local: null })
    await page.reload()
    await page.waitForFunction(() => !!window.SpliceSession)
    await page.evaluate(() => SpliceSession.ready)
    assert.equal(await page.evaluate(() => SpliceAuth.ready), true, 'a reload of the desktop window lost the session')
    assert.equal(await page.evaluate(() => fetch('/api/ingest/settings').then(response => response.status)), 200)
    await page.evaluate(() => { window.showSaveFilePicker = undefined })  // the reload dropped it (saves download)
    console.log('The desktop window keeps its session across a reload, from sessionStorage only.')
  } catch (error) {
    await app.close()
    throw error
  }
  try {
    await page.evaluate(() => SpliceSession.newProject({ name: 'Windows Installer', width: 640, height: 360, fps: 25 }))
    await page.locator('#media-input').setInputFiles(['assets/ridge.mp4', 'assets/score.wav'])
    await page.waitForFunction(() => Editor.get().project.media.length === 2)
    await page.evaluate(() => {
      for (const source of Editor.get().project.media) Editor.addToTimeline(source.id)
      for (const clip of Editor.get().project.clips) Editor.updateClip(clip.id, { duration: 7.04 })
      Editor.seek(0.4)
      Editor.addTitle()
      Editor.updateClip(Editor.get().selected.id, { title: 'Splice on Windows' })
    })
    await page.waitForFunction(() => Editor.get().video.readyState >= 2)
    await page.screenshot({ path: path.join(proof, 'Windows-editor.png') })
    await page.locator('#save-project').click()
    await waitForFile(native)
    assert.equal(readFileSync(native).readUInt16BE(), 0x1f8b)
    await page.waitForFunction(() => document.getElementById('save-status').hidden)
    await page.locator('#project-input').setInputFiles(native)
    await page.waitForFunction(() => Editor.get().project.premiereOriginal && !document.getElementById('project-loading'))
    assert.equal(await page.evaluate(() => Editor.get().project.clips.find(clip => clip.type === 'title').title), 'Splice on Windows')
    await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0].setSize(1120, 780))
    await page.locator('#export-video').click()
    console.log('Starting the first export after Premiere reopen.')
    await page.locator('.studio-dialog [type=submit]').click()
    await page.waitForFunction(() => !document.querySelector('.studio-dialog [type=submit]').disabled,
      null, { timeout: 25000 })
    const firstStatus = await page.locator('.render-state').textContent()
    assert.ok(firstStatus.startsWith('MP4 exported'), firstStatus)
    await waitForFile(rendered)
    require('node:fs').unlinkSync(rendered)
    console.log('First export passed. Checking cancel and retry.')
    await page.locator('.studio-dialog [type=submit]').click()
    await page.waitForFunction(() => document.querySelector('.studio-dialog [data-cancel]')?.textContent === 'Cancel render')
    await page.locator('.studio-dialog [data-cancel]').click()
    await page.waitForFunction(() => document.querySelector('.render-state')?.textContent === 'Render cancelled.')
    await page.locator('.studio-dialog [type=submit]').click()
    await page.waitForFunction(() => {
      const render = document.querySelector('.studio-dialog [type=submit]')
      return render && !render.disabled
    }, null, { timeout: 45000 })
    const status = await page.locator('.render-state').textContent()
    assert.ok(status.startsWith('MP4 exported'), status)
    await waitForFile(rendered)
    const { streams } = JSON.parse(execFileSync(ffprobe, [
      '-v', 'error', '-show_entries', 'stream=codec_name,nb_frames,width,height', '-of', 'json', rendered
    ], { encoding: 'utf8', timeout: 10000 }))
    assert.deepEqual(streams[0], { codec_name: 'h264', width: 640, height: 360, nb_frames: '176' })
    assert.equal(streams[1].codec_name, 'aac')
    await page.screenshot({ path: path.join(proof, 'Windows-export.png') })
    console.log(JSON.stringify({ native, rendered, streams, cancelledThenRetried: true }))
  } catch (error) {
    await page.screenshot({ path: path.join(proof, 'Windows-error.png') }).catch(() => {})
    console.error(await page.locator('.render-state').allTextContents())
    try {
      const powershell = path.join(process.env.SystemRoot, 'System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe')
      console.error(execFileSync(powershell, [
        '-NoProfile', '-NonInteractive', '-Command',
        `Get-CimInstance Win32_Process | Where-Object { $_.Name -in 'python.exe','ffmpeg.exe','ffprobe.exe' } | Select-Object Name,ProcessId,ParentProcessId,CommandLine | ConvertTo-Json -Compress`
      ], { timeout: 8000, encoding: 'utf8' }))
    } catch (diagnosticError) {
      console.error(diagnosticError.message)
    }
    throw error
  } finally {
    await app.close()
  }

  ;({ app, page } = await windowForEditor())
  try {
    assert.equal(await page.evaluate(() => Editor.get().project.clips.find(clip => clip.type === 'title').title), 'Splice on Windows')
    console.log('The installed app restored its edit after restarting.')
    await crashAndRecover(app)
  } catch (error) {
    killTree(app)  // a recovery prompt or a stuck window would keep app.close() waiting
    throw error
  } finally {
    await Promise.race([app.close().catch(() => {}), new Promise(resolve => setTimeout(resolve, 20000))])
  }
}

const sleep = ms => new Promise(resolve => setTimeout(resolve, ms))
// Whether a process still runs. Signal 0 only checks (Windows: the process is open and has no exit
// code yet), so a dead renderer whose handle Chromium still holds counts as gone.
const running = pid => { try { process.kill(pid, 0); return true } catch { return false } }

function killTree(app) {
  const pid = app.process().pid
  try {
    if (windows) execFileSync('taskkill', ['/PID', String(pid), '/T', '/F'], { stdio: 'ignore', timeout: 10000 })
    else app.process().kill('SIGKILL')
  } catch {}
}

// The renderer's state as the main process sees it, and (Windows) as the OS does.
async function rendererState(app, pid) {
  const state = await app.evaluate(({ app: electronApp, BrowserWindow }) => {
    const contents = BrowserWindow.getAllWindows()[0]?.webContents
    return {
      windows: BrowserWindow.getAllWindows().length,
      url: contents?.getURL(), crashed: contents?.isCrashed(), loading: contents?.isLoading(),
      pid: contents?.getOSProcessId(), frame: contents?.mainFrame?.osProcessId,
      metrics: electronApp.getAppMetrics().map(({ pid, type, name }) => ({ pid, type, name })),
      gone: globalThis.spliceTestGone || []
    }
  })
  state.running = running(pid)
  if (windows) {
    try {
      state.tasklist = execFileSync('tasklist', ['/FI', `PID eq ${pid}`, '/FO', 'CSV', '/NH'], { encoding: 'utf8', timeout: 10000 }).trim()
    } catch (error) { state.tasklist = error.message }
  }
  return state
}

// A renderer crash: the window loads the editor again by itself, through a fresh one-time launch
// link from the same server (main.cjs recoverWindow), with a working session and the edit
// restored. Checked from the main process (Playwright's page stays dead after a crash).
//
// The crash must really happen before recovery is checked: the old renderer has exited, the window
// had render-process-gone, and a new launch request reached the server.
async function crashAndRecover(app) {
  // The server's request log (main.cjs prints it under SPLICE_TEST_TRACE): launch requests after
  // the crash come from recoverWindow, since the test never opens one.
  let launchRequests = 0, counting = false, partial = ''
  app.process().stderr.on('data', chunk => {
    partial += chunk
    const lines = partial.split('\n')
    partial = lines.pop()
    for (const line of lines) if (counting && line.includes('"GET /?launch=')) launchRequests++
  })
  // Wait for the page to settle: crashing mid-load says nothing about recovery, and a renderer
  // that is being swapped for another is not the one the window ends up with.
  let before, stableSince = 0
  for (const deadline = Date.now() + 20000; Date.now() < deadline;) {
    const now = await app.evaluate(({ BrowserWindow }) => {
      const contents = BrowserWindow.getAllWindows()[0].webContents
      return contents.isLoading() || contents.isCrashed() ? null : contents.getOSProcessId()
    })
    if (now && now === before) {
      if (Date.now() - stableSince >= 1500) break
    } else { before = now; stableSince = Date.now() }
    await sleep(250)
  }
  assert.ok(before, 'the editor window never finished loading before the crash')
  // Recorded in the main process when it happens: the reason, and when the old renderer stopped
  // running (checked every 20 ms from that moment; a new renderer starts only after recoverWindow
  // fetched its link, so a reused pid cannot be taken for the old one).
  await app.evaluate(({ BrowserWindow }, pid) => {
    globalThis.spliceTestGone = []
    BrowserWindow.getAllWindows()[0].webContents.on('render-process-gone', (event, details) => {
      const running = () => { try { process.kill(pid, 0); return true } catch { return false } }
      const record = { reason: details.reason, exitCode: details.exitCode, oldPidRunning: running(), oldPidExitedAfterMs: null }
      globalThis.spliceTestGone.push(record)
      const start = Date.now()
      const timer = setInterval(() => {
        if (!running()) record.oldPidExitedAfterMs = Date.now() - start
        if (record.oldPidExitedAfterMs !== null || Date.now() - start > 5000) clearInterval(timer)
      }, 20)
    })
  }, before)
  console.log('Before the crash:', JSON.stringify(await rendererState(app, before)))
  counting = true

  // The renderer is crashed from outside the page (the page cannot reach any of these). Each way is
  // tried only if the previous one did not end the renderer within 10 seconds, and the log says
  // which one did; any of them is a real renderer death for recoverWindow.
  const ways = {
    // The DevTools protocol's Page.crash: the renderer crashes itself, as a real crash does.
    'Page.crash': () => app.evaluate(async ({ BrowserWindow }) => {
      const { debugger: devtools } = BrowserWindow.getAllWindows()[0].webContents
      if (!devtools.isAttached()) devtools.attach('1.3')
      devtools.sendCommand('Page.crash').catch(() => {})
    }),
    // Terminate it by its exact pid, outside Electron.
    taskkill: async () => {
      if (!windows) return process.kill(before, 'SIGKILL')
      try {
        console.log(execFileSync('taskkill', ['/PID', String(before), '/F'], { encoding: 'utf8', timeout: 10000 }).trim())
      } catch (error) { console.log(`taskkill failed: ${error.message} ${error.stdout || ''}`) }
    },
    forcefullyCrashRenderer: () => app.evaluate(({ BrowserWindow }) =>
      BrowserWindow.getAllWindows()[0].webContents.forcefullyCrashRenderer())
  }
  let gone = []
  for (const [way, crash] of Object.entries(ways)) {
    try { await crash() } catch (error) { console.log(`${way} failed: ${error.message}`) }
    for (const deadline = Date.now() + 10000; !gone.length && Date.now() < deadline;) {
      await sleep(100)
      gone = await app.evaluate(() => globalThis.spliceTestGone)
    }
    if (gone.length) {
      console.log(`${way} ended the renderer (pid ${before}): ${JSON.stringify(gone[0])}`)
      break
    }
    console.log(`${way} did not end the renderer within 10 s:`, JSON.stringify(await rendererState(app, before)))
  }
  if (!gone.length && process.env.SPLICE_HANDLE_EXE) {  // TEMPORARY diagnostic: does the server hold the pipe?
    const server = execFileSync('tasklist', ['/FO', 'CSV', '/NH', '/FI', 'IMAGENAME eq python.exe'], { encoding: 'utf8' })
      .split('\n').map(line => line.split('","')[1]).filter(Boolean)
    for (const pid of [...server, String(app.process().pid)]) {
      try {
        const out = execFileSync(process.env.SPLICE_HANDLE_EXE, ['-accepteula', '-nobanner', '-a', '-p', pid], { encoding: 'utf8', timeout: 60000 })
        const lines = out.split('\n').filter(line => /: (File|Process|Section|Event) /.test(line) || /pid:/.test(line))
        console.log(`handles of ${pid}: ${lines.length} shown of ${out.split('\n').length}\n` + lines.slice(0, 150).join('\n'))
      } catch (error) { console.log(`handle64 -p ${pid} failed: ${error.message.slice(0, 300)}`) }
    }
    for (const pid of server) { try { execFileSync('taskkill', ['/PID', pid, '/F'], { encoding: 'utf8' }) } catch {} }
    for (let i = 0; i < 30 && !gone.length; i++) {
      await sleep(100)
      gone = await app.evaluate(() => globalThis.spliceTestGone).catch(() => [])
    }
    console.log(`After killing the server ${server}: render-process-gone ${gone.length ? JSON.stringify(gone) : 'still not fired'}`)
    gone = []
  }
  assert.ok(gone.length, 'no way of crashing ended the renderer: the window never had render-process-gone')
  assert.notEqual(gone[0].reason, 'clean-exit')
  for (let i = 0; i < 60 && gone[0].oldPidExitedAfterMs === null; i++) {
    await sleep(100)
    gone = await app.evaluate(() => globalThis.spliceTestGone)
  }
  assert.notEqual(gone[0].oldPidExitedAfterMs, null, `the old renderer (pid ${before}) still ran 5 s after render-process-gone`)
  let recovered = null, seen = null
  for (const deadline = Date.now() + 45000; !recovered && Date.now() < deadline;) {
    await sleep(250)
    // Each probe is bounded: a script sent to a page that then navigates (the launch page goes on
    // to /) never settles.
    ;({ recovered, seen } = await app.evaluate(async ({ BrowserWindow }) => {
      const contents = BrowserWindow.getAllWindows()[0]?.webContents
      const seen = contents ? { url: contents.getURL(), crashed: contents.isCrashed(), loading: contents.isLoading(),
                                pid: contents.getOSProcessId() } : null
      if (!contents || seen.crashed || seen.loading || seen.url.includes('launch=')) return { recovered: null, seen }
      const probe = contents.executeJavaScript(`(async () => {
        if (!window.SpliceSession || !window.SpliceAuth || SpliceAuth.ready !== true) return null
        await SpliceSession.ready
        return { title: Editor.get().project.clips.find(clip => clip.type === 'title')?.title ?? null,
                 api: (await fetch('/api/ingest/settings')).status, local: localStorage.getItem('splice-session') }
      })()`).catch(() => null)
      return { recovered: await Promise.race([probe, new Promise(resolve => setTimeout(() => resolve(null), 3000))]), seen }
    }))
  }
  if (!recovered) console.error('The window after the renderer crash:', JSON.stringify(await rendererState(app, before)))
  assert.deepEqual(recovered, { title: 'Splice on Windows', api: 200, local: null }, 'the window did not recover from a renderer crash')
  assert.ok(launchRequests >= 1, 'no new launch request reached the server after the crash')
  console.log(`The desktop window recovered from a renderer crash (${gone[0].reason}, old renderer ${before} gone, ` +
    `now ${seen.pid}) through ${launchRequests} fresh launch link, with its session and edit.`)
}

// A decoder the user put on PATH is found, as GET /api/raw/decoders reports it, while every
// FFmpeg lookup and run still uses the bundled FFmpeg, although the same folder has an ffmpeg.
async function decodersOnUserPath() {
  mkdirSync(proof, { recursive: true })
  const folder = path.join(workspace, 'user tools')
  const ran = path.join(workspace, 'user-ffmpeg-ran.txt')
  mkdirSync(folder)
  const stub = name => path.join(folder, name + (windows ? '.cmd' : ''))
  for (const name of ['braw-decode', 'ffmpeg', 'ffprobe']) {
    const record = name === 'braw-decode' ? '' : windows ? `echo ${name}>>"${ran}"\r\n` : `echo ${name} >> '${ran}'\n`
    writeFileSync(stub(name), windows ? `@echo off\r\n${record}exit /b 9\r\n` : `#!/bin/sh\n${record}exit 9\n`, { mode: 0o755 })
  }
  const bundled = name => path.join(installed, 'resources', 'ffmpeg', name + (windows ? '.exe' : ''))
  const same = (a, b) => windows ? path.resolve(a).toLowerCase() === path.resolve(b).toLowerCase() : path.resolve(a) === path.resolve(b)
  const { app, page } = await windowForEditor([folder])
  try {
    const { decoders } = await page.evaluate(() => fetch('/api/raw/decoders').then(response => response.json()))
    const braw = decoders.find(decoder => decoder.id === 'braw')
    assert.equal(braw.available, true, `braw-decode on the user's PATH was not found: ${JSON.stringify(braw)}`)
    assert.ok(same(realpathSync.native(braw.path), realpathSync.native(stub('braw-decode'))), braw.path)
    const prores = decoders.find(decoder => decoder.id === 'prores_raw')
    if (windows) assert.equal(prores.available, true, 'the bundled FFmpeg 9.1 has prores_raw')
    if (prores.available) assert.ok(same(prores.path, bundled('ffmpeg')), `prores_raw uses ${prores.path}`)
    // The export dialog's capabilities: found, and test encodes run, with the bundled FFmpeg.
    const { machine } = await page.evaluate(() => fetch('/api/delivery/capabilities').then(response => response.json()))
    assert.ok(same(machine.ffmpeg, bundled('ffmpeg')), `delivery uses ${machine.ffmpeg}`)
    assert.ok(!existsSync(ran), `the user's ffmpeg ran: ${existsSync(ran) && readFileSync(ran, 'utf8')}`)
    const report = { userPath: folder, braw: braw.path, proresRaw: prores.path, deliveryFFmpeg: machine.ffmpeg,
      userFFmpegRan: false }
    writeFileSync(path.join(proof, 'user-path.json'), JSON.stringify(report, null, 2))
    console.log(JSON.stringify(report))
  } finally {
    await app.close()
  }
}

;(process.argv[2] === '--user-path' ? decodersOnUserPath : main)()
  .catch(error => { console.error(error); process.exitCode = 1 })
  // Nothing left open (a pipe of a killed app) may keep the step waiting for its timeout.
  .finally(() => setTimeout(() => process.exit(), 2000).unref())
