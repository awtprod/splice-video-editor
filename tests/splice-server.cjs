/* Start `python3 server.py` and open Splice the way a user does.
 *
 * The server prints a one-time launch link as its first stdout line; only
 * that link hands a browser the session cookie and, in the tab's
 * sessionStorage, the page secret (server.py explains why both are needed).
 * A real browser's other tabs do not have the secret; for tests, every other
 * tab of the first context and every shared context get it copied in. Use:
 *
 *   const {startSplice} = require('./splice-server.cjs');
 *   const splice = await startSplice({root, env: {HOME: temp}});
 *   await splice.open(page);          // launch link, then waits for SpliceSession.ready
 *   await other.goto(splice.url);     // more tabs in the same browser context
 *   await splice.share(newContext);   // another context gets the same session
 *   await splice.open(page, {copy: false});  // first open only: other tabs stay without the secret
 *   await splice.stop();
 *
 * Every page of a context this opens or shares turns a Content-Security-Policy
 * violation into a page error, so a test that collects page errors fails on one.
 *
 * `splice.url` is the plain origin (http://127.0.0.1:<port>); `splice.process`
 * is the child process; `splice.logs()` returns the stderr tail. */
const {spawn} = require('node:child_process');
const path = require('node:path');

async function startSplice({root = path.resolve(__dirname, '..'), env = {}, port = 0} = {}) {
  const child = spawn('python3', ['-u', 'server.py', '--port', String(port)], {
    cwd: root, env: {...process.env, ...env}, stdio: ['ignore', 'pipe', 'pipe']});
  let logs = '';
  child.stderr.on('data', chunk => { logs = (logs + chunk).slice(-4000); });
  let launchUrl;
  try {
    launchUrl = await new Promise((resolve, reject) => {
      let buffer = '';
      const timer = setTimeout(() => reject(Error('No launch link from server.py ' + logs)), 20000);
      child.stdout.on('data', chunk => {
        buffer += chunk;
        const end = buffer.indexOf('\n');
        if (end >= 0) { clearTimeout(timer); resolve(buffer.slice(0, end).trim()); }
      });
      child.once('error', error => { clearTimeout(timer); reject(error); });
      child.once('exit', code => { clearTimeout(timer); reject(Error('Server exited ' + code + ' ' + logs)); });
    });
  } catch (error) {
    if (child.exitCode === null) child.kill('SIGKILL');
    throw error;
  }
  const url = new URL(launchUrl).origin;
  let session, secret;
  const granted = new WeakSet(), watched = new WeakSet();
  async function watchPolicy(context) {
    if (watched.has(context)) return;
    watched.add(context);
    await context.addInitScript(() => {
      document.addEventListener('securitypolicyviolation', event => {
        setTimeout(() => { throw Error(`Content-Security-Policy violation: ${event.violatedDirective} blocked ${event.blockedURI || 'inline'}`); });
      });
    });
  }
  // Copied in before the page's scripts run. A secret the launch link itself stored there (a newer
  // server on the same port, say) is never replaced by an older copy.
  async function copySecret(context) {
    await context.addInitScript(([origin, value]) => {
      if (location.origin !== origin) return;
      try {
        const current = JSON.parse(sessionStorage.getItem('splice-session') || 'null');
        if (!current || current.copied) sessionStorage.setItem('splice-session', JSON.stringify({...JSON.parse(value), copied: true}));
      } catch {}
    }, [url, secret]);
  }
  async function grant(context) {
    if (granted.has(context)) return;
    await watchPolicy(context);
    await context.addCookies(session);
    await copySecret(context);
    granted.add(context);
  }
  return {
    process: child, url, launchUrl, logs: () => logs,
    async open(page, {copy = true} = {}) {
      if (session) await grant(page.context());
      else await watchPolicy(page.context());
      await page.goto(session ? url : launchUrl);
      if (!session) {
        await page.waitForURL(url + '/');
        session = (await page.context().cookies(url)).filter(cookie => cookie.name.startsWith('splice_session_'));
        secret = await page.evaluate(() => sessionStorage.getItem('splice-session'));
        granted.add(page.context());
        if (copy) await copySecret(page.context());
      }
      await page.evaluate(() => SpliceSession.ready);
      return page;
    },
    async share(context) {
      if (!session) throw Error('Open Splice once before sharing its session');
      await grant(context);
      return context;
    },
    async stop() {
      if (child.exitCode !== null || child.signalCode) return;
      const ended = new Promise(resolve => child.once('exit', resolve));
      child.kill('SIGTERM');
      const timer = setTimeout(() => child.kill('SIGKILL'), 10000);
      await ended;
      clearTimeout(timer);
    },
  };
}

module.exports = {startSplice};
