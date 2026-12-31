const { app, BrowserWindow, dialog, session } = require('electron')
const { spawn } = require('node:child_process')
const { delimiter, join } = require('node:path')

// The editor keeps drafts in the page's IndexedDB, which belongs to one origin,
// so the port stays fixed across launches. SPLICE_PORT exists for test runs.
const port = Number.parseInt(process.env.SPLICE_PORT || '47834', 10)
const origin = `http://127.0.0.1:${port}`
const windows = process.platform === 'win32'
let editor
let backend
let shuttingDown = false
// Lines the server prints after its first (the launch link): answers to "relaunch" requests.
const launchWaiters = []

// What the editor's own pages may use; everything else (camera, microphone, screen
// capture, clipboard, geolocation, MIDI, HID, USB, ...) is refused, and nothing is
// granted to any other origin. Splice uses fullscreen for the program monitor,
// notifications when a queued render finishes, and the File System Access API
// (readwrite on a project file the user picked).
const PERMISSIONS = new Set(['fullscreen', 'notifications', 'fileSystem'])

function fromEditor(address) {
  try { return new URL(address).origin === origin } catch { return false }
}

function guardPermissions(target) {
  target.setPermissionRequestHandler((contents, permission, callback, details) => {
    callback(PERMISSIONS.has(permission) && fromEditor(details?.requestingUrl || contents?.getURL()))
  })
  target.setPermissionCheckHandler((contents, permission, requestingOrigin) =>
    PERMISSIONS.has(permission) && fromEditor(requestingOrigin))
}

// Chromium's profile and caches are per machine, so they live under
// %LOCALAPPDATA%\Splice (next to the media cache), not in the roaming profile
// Electron would pick by default. An explicit --user-data-dir still wins.
if (windows && !app.commandLine.hasSwitch('user-data-dir')) {
  const local = process.env.LOCALAPPDATA || join(app.getPath('home'), 'AppData', 'Local')
  app.setPath('userData', join(process.env.SPLICE_DATA_DIR || join(local, 'Splice'), 'desktop'))
}

// The folders of a PATH value. Windows: ';' separates them, double quotes are dropped and may
// enclose a ';', and blank entries are skipped.
function pathEntries(value) {
  if (!windows) return value.split(delimiter).filter(entry => entry !== '')
  const entries = []
  let entry = ''
  let quoted = false
  for (const character of value + ';') {
    if (character === '"') quoted = !quoted
    else if (character === ';' && !quoted) {
      if (entry.trim()) entries.push(entry.trim())
      entry = ''
    } else entry += character
  }
  return entries
}

// The server's environment. PATH is the bundled FFmpeg folder first, then the user's own
// PATH: camera RAW decoders (braw-decode, REDline, ...) are found there. SPLICE_FFMPEG_DIR
// makes the server run and report the bundled FFmpeg by its path, so another FFmpeg on the
// computer is never used. Windows names the variable in any case ("Path" usually); exactly
// one is passed on.
function serverEnvironment(root) {
  const isPath = name => windows ? name.toLowerCase() === 'path' : name === 'PATH'
  const env = {}
  let inherited = ''
  for (const [name, value] of Object.entries(process.env)) {
    if (name.toLowerCase() !== 'path') env[name] = value
    else if (isPath(name) && !inherited) inherited = value || ''
  }
  const ffmpeg = join(root, 'ffmpeg')
  env[windows ? 'Path' : 'PATH'] = [ffmpeg, ...pathEntries(inherited)]
    .map(entry => windows && entry.includes(';') ? `"${entry}"` : entry)
    .join(windows ? ';' : delimiter)
  env.SPLICE_FFMPEG_DIR = ffmpeg
  return env
}

// Why the editor server ended, for a person: how it ended (exit code or signal, after `lead`; no
// lead gives the lines alone) and the lines of
// its error output that say why (a Python exception's last line, a startup message), never its
// HTTP access log ('127.0.0.1 - - [date] "GET /media/... HTTP/1.1" 200 -'), which is most of what
// a server that ran for a while wrote last.
const ACCESS_LOG = /^\S+ - - \[[^\]]*\] "/
function engineReason(lead, stderr, code, signal) {
  const how = !lead ? '' : signal ? `${lead}: it was stopped (${signal}).` : code != null ? `${lead}: it exited with code ${code}.` : `${lead}.`
  const lines = String(stderr || '').split(/\r?\n/).map(line => line.trimEnd()).filter(line => line.trim() && !ACCESS_LOG.test(line))
  // A traceback: its last line names the error; the frames above it are for a bug report.
  const traceback = lines.findLastIndex(line => line.startsWith('Traceback ('))
  const said = (traceback >= 0 ? lines.slice(-1) : lines.slice(-4)).map(line => line.length > 300 ? line.slice(0, 297) + '…' : line)
  return [how, said.join('\n')].filter(Boolean).join('\n\n')
}

function startBackend() {
  const root = process.resourcesPath
  const source = join(root, 'splice')
  const env = windows ? serverEnvironment(root) : { ...process.env }
  env.PYTHONDONTWRITEBYTECODE = '1'
  env.PYTHONUTF8 = '1'
  const python = windows ? join(root, 'python', 'python.exe') : '/usr/bin/python3'
  const child = spawn(python, [
    '-B', '-u', join(source, 'server.py'), '--port', String(port), '--exit-with-stdin', '--require-ffmpeg-features'
  ], {
    cwd: source,
    env,
    // Gives Python a hidden console that FFmpeg and render workers inherit, so
    // no console window opens for any child process.
    windowsHide: true,
    stdio: ['pipe', 'pipe', 'pipe']
  })
  backend = child
  let stderr = ''
  let ready = false
  child.stdin.on('error', error => console.error(error.message))
  child.stderr.on('data', chunk => {
    stderr = (stderr + chunk).slice(-1800)
    if (process.env.SPLICE_TEST_TRACE) console.error(chunk.toString().trimEnd())
  })
  return new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error('The editor server did not start within 40 seconds.')), 40000)
    let startup = ''
    let later = ''
    child.stdout.on('data', chunk => {
      if (ready) {
        later += chunk
        let end
        while ((end = later.indexOf('\n')) >= 0) {
          const line = later.slice(0, end).trim()
          later = later.slice(end + 1)
          launchWaiters.shift()?.(line)
        }
        return
      }
      startup += chunk
      if (!startup.includes('\n')) return
      clearTimeout(timeout)
      const address = startup.split('\n', 1)[0].trim()
      startup = ''
      // The first line is the server's one-time launch link, which sets the
      // session cookie for this window.
      let link
      try { link = new URL(address) } catch { link = null }
      if (!link || link.origin !== origin || link.pathname !== '/' || !link.searchParams.get('launch')) {
        reject(new Error('The editor server returned an unexpected startup address.'))
        return
      }
      ready = true
      resolve(link.href)
    })
    child.once('error', error => {
      backend = null
      clearTimeout(timeout)
      reject(error)
    })
    child.once('exit', (code, signal) => {
      backend = null
      clearTimeout(timeout)
      while (launchWaiters.length) launchWaiters.shift()(null)
      if (!ready) {
        // At start the server's own last words are the reason ("Splice cannot start: ...").
        reject(new Error(engineReason('', stderr, code, signal) || `The editor server exited (${code ?? signal}).`))
      } else if (!shuttingDown) {
        restartBackend(engineReason('The editor server stopped', stderr, code, signal))
      }
    })
  })
}

// The editor server stopped while the window was open (killed, crashed). The window says
// "Splice's engine stopped" and refuses edits meanwhile (engine-status.js), and its draft is in the
// page's recovery store. Start the server again on the same port (the drafts belong to that
// origin) and load the editor through its new one-time launch link; the editor reopens the draft.
// At most three restarts in five minutes, then say so and quit as before.
const backendRestarts = []
async function restartBackend(reason) {
  const now = Date.now()
  backendRestarts.push(now)
  while (backendRestarts.length && now - backendRestarts[0] > 300000) backendRestarts.shift()
  if (backendRestarts.length > 3) {
    const message = `Splice’s engine stopped ${backendRestarts.length} times within five minutes, so Splice is closing ` +
      `instead of starting it again. Your draft is saved and reopens the next time you start Splice.\n\n${reason}`
    console.error(`Splice: ${message.replace(/\n+/g, ' ')}`)
    dialog.showErrorBox('Splice stopped', message)
    app.quit()
    return
  }
  console.error(`Splice: ${reason.replace(/\n+/g, ' ')} Starting it again.`)
  try {
    const link = await startBackend()
    if (shuttingDown) return
    if (editor && !editor.isDestroyed()) await editor.loadURL(link)
  } catch (error) {
    if (shuttingDown) return
    dialog.showErrorBox('Splice could not restart its engine', error.message)
    app.quit()
  }
}

// A fresh one-time launch link from the running server (its "relaunch" request on the pipe that
// also tells it to stop when this process ends). Null if the server is gone or does not answer.
function freshLaunchLink() {
  const child = backend
  if (!child || !child.stdin.writable) return Promise.resolve(null)
  return new Promise(resolve => {
    const timer = setTimeout(() => finish(null), 10000)
    function finish(line) {
      clearTimeout(timer)
      const index = launchWaiters.indexOf(finish)
      if (index >= 0) launchWaiters.splice(index, 1)
      let link
      try { link = line && new URL(line) } catch { link = null }
      resolve(link && link.origin === origin && link.pathname === '/' && link.searchParams.get('launch') ? link.href : null)
    }
    launchWaiters.push(finish)
    child.stdin.write('relaunch\n')
  })
}

// The window's page died (a renderer crash, the renderer killed, out of memory). The editor
// server is still running, with the user's media, queue and exports: load the editor again in
// the same window through a new one-time launch link (the page secret lived in the dead page's
// sessionStorage). The editor restores the open project from its local recovery copy. If that
// cannot be done, or the page keeps dying, say so and offer to restart Splice instead of
// leaving a blank window with no menu.
const crashes = []
async function recoverWindow(win, details) {
  if (shuttingDown || win.isDestroyed()) return
  const now = Date.now()
  crashes.push(now)
  while (crashes.length && now - crashes[0] > 60000) crashes.shift()
  const link = crashes.length <= 3 ? await freshLaunchLink() : null
  if (win.isDestroyed()) return
  console.error(`Splice: the window's page ended (${details.reason}, exit code ${details.exitCode}); ` +
    (link ? 'loading the editor again through a fresh launch link.' : `not reloading it (crash ${crashes.length} in a minute, or no link).`))
  if (link) {
    try {
      await win.loadURL(link)
      return
    } catch (error) {
      console.error(`Splice could not reload its window: ${error.message}`)
    }
  }
  const { response } = await dialog.showMessageBox(win, {
    type: 'error',
    title: 'Splice',
    message: 'The Splice window stopped working.',
    detail: `Its page ended (${details.reason}). Your media, proxies and exports are safe; the editor restores ` +
      'your open project from its recovery copy when it opens again.',
    buttons: ['Restart Splice', 'Quit'],
    defaultId: 0,
    cancelId: 1,
    noLink: true
  })
  if (response === 0) app.relaunch()
  app.quit()
}

if (!app.requestSingleInstanceLock()) {
  app.quit()
} else {
  // The server starts now, while this script first runs and before Electron is ready: Chromium has
  // not started any child process yet. On Windows, Node starts a child with every inheritable
  // handle of this process, and while Chromium starts its GPU, network, utility and renderer
  // processes, the child's end of each one's IPC pipe is briefly inheritable. Started during
  // that (as from app.whenReady), the server kept such a pipe end open for good, so when that
  // process died its pipe never broke and Chromium never saw it go: a crashed window was never
  // reported (no render-process-gone) and stayed blank.
  const backendStarting = startBackend()
  backendStarting.catch(() => {})  // reported below, once dialogs can be shown
  app.on('second-instance', () => {
    if (!editor) return
    if (editor.isMinimized()) editor.restore()
    editor.focus()
  })
  app.on('window-all-closed', () => app.quit())
  app.on('before-quit', event => {
    if (!backend) return
    event.preventDefault()
    if (shuttingDown) return
    shuttingDown = true
    const child = backend
    const deadline = setTimeout(() => child.kill(), 8000)
    child.once('close', () => {
      clearTimeout(deadline)
      app.quit()
    })
    child.stdin.end()
  })
  app.on('web-contents-created', (event, contents) => {
    contents.on('will-attach-webview', attaching => attaching.preventDefault())
  })
  app.whenReady().then(async () => {
    guardPermissions(session.defaultSession)
    const launch = await backendStarting
    editor = new BrowserWindow({
      width: 1480,
      height: 960,
      title: 'Splice',
      backgroundColor: '#101112',
      webPreferences: { nodeIntegration: false, contextIsolation: true, sandbox: true }
    })
    editor.on('closed', () => { editor = null })
    const win = editor
    win.webContents.on('render-process-gone', (event, details) => {
      if (details.reason !== 'clean-exit') recoverWindow(win, details)
    })
    editor.removeMenu()
    editor.webContents.setWindowOpenHandler(() => ({ action: 'deny' }))
    for (const event of ['will-navigate', 'will-redirect']) {
      editor.webContents.on(event, (navigation, address) => {
        if (new URL(address).origin !== origin) navigation.preventDefault()
      })
    }
    await editor.loadURL(launch)
  }).catch(error => {
    dialog.showErrorBox('Splice could not start', error.message)
    app.quit()
  })
}
