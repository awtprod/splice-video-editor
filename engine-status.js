// "Splice's engine stopped": what the page does when its local server (server.py) stops or restarts.
//
// The page checks /api/ping every few seconds, and at once when any request to the server fails
// to connect. Three states:
//   running    the server that opened this page answers;
//   stopped    nothing answers (killed, crashed, or the computer is busy for a long time), or
//              something that cannot prove it is this launch's engine does ('foreign'): a banner
//              says the engine stopped and is reconnecting, and every edit is refused
//              (Editor.setEditBlock), since nothing could save or export it. The draft as of the
//              last edit is written to this browser's recovery store first;
//   restarted  a server answers but refuses this page's secret: a new server process (the desktop
//              app restarts its engine by itself and reloads this window through a fresh launch
//              link). The page cannot let itself in, by design: only a launch link can. The banner
//              asks for the new link (python3 server.py prints one; Enter in its terminal prints
//              another) and opens it here, after writing the draft, which the editor then restores.
// If the same server answers again (it was only paused), editing resumes where it was.
window.SpliceEngine = (() => {
  const RUNNING_EVERY = 4000, DOWN_EVERY = 1500, TIMEOUT = 8000;
  let state = 'running', timer = 0, slow = 0, banner = null, checking = null;
  const nativeFetch = window.fetch.bind(window);
  const BLOCK = "Splice's engine stopped, so edits are paused until it reconnects. Your draft is safe in this browser.";

  // One check: 'running', 'stopped' or 'restarted'. A slow answer counts as stopped only the
  // second time in a row (an export can keep the machine busy).
  // Running means proven: the answer must carry this launch's engine proof (splice-auth.js), so a
  // different program that took the port (any status, any body) counts as stopped, not back.
  async function probe() {
    try {
      const nonce = Array.from(crypto.getRandomValues(new Uint8Array(18)), byte => byte.toString(16).padStart(2, '0')).join('');
      const response = await nativeFetch('/api/ping?nonce=' + nonce, {cache: 'no-store', signal: AbortSignal.timeout(TIMEOUT)});
      slow = 0;
      if (response.status === 403) return 'restarted';
      if (!response.ok) return 'foreign';
      const body = await response.json().catch(() => null);
      if (body?.ok !== true || !await window.SpliceAuth?.provesEngine?.(nonce, body.proof)) return 'foreign';
      return 'running';
    } catch (error) {
      if (error?.name === 'TimeoutError' && ++slow < 2) return state;
      return 'stopped';
    }
  }
  function check() {
    checking ||= probe().then(next => { checking = null; set(next); return next; });
    return checking;
  }
  function schedule() {
    clearTimeout(timer);
    timer = setTimeout(check, state === 'running' ? RUNNING_EVERY : DOWN_EVERY);
  }
  function set(next) {
    const previous = state;
    state = next;
    schedule();
    if (next === previous) return;
    document.body.classList.toggle('engine-stopped', next !== 'running');
    if (next === 'running') {
      window.Editor.setEditBlock(null);
      banner?.remove(); banner = null;
      window.SpliceWorkspace?.notify?.("Splice's engine is back. Editing resumed.");
      return;
    }
    window.Editor.setEditBlock(next === 'restarted' ?
      "Splice's engine restarted. Reconnect from its launch link (see the banner) to keep editing; your draft is safe." : BLOCK);
    // 'foreign' (something else answers on the port) and 'stopped' look the same to the editor.
    // The last edits are in this browser's recovery store before anything else happens.
    window.SpliceSession?.flush?.().catch(() => {});
    document.querySelector('.toast')?.remove();
    show(next);
  }

  function show(kind) {
    banner?.remove();
    banner = document.createElement('div');
    banner.className = 'engine-banner' + (kind === 'restarted' ? ' is-back' : '');
    banner.setAttribute('role', 'alert');
    if (kind === 'stopped' || kind === 'foreign') {
      // The draft lives in this browser for this address (127.0.0.1:port): a Splice started again
      // on another port opens without it, so the banner says so and offers a copy that needs no engine.
      banner.innerHTML = '<strong><span class="spinner" aria-hidden="true"></span>Splice’s engine stopped — reconnecting…</strong>' +
        (kind === 'foreign' ? '<p class="engine-foreign">Another program is answering on port ' + esc(location.port) + ', not Splice’s engine.</p>' : '') +
        '<p>Your draft is saved in this browser up to your last edit. Editing, exports and Premiere saves are paused until the engine is back. ' +
        'If it does not come back, start Splice again on this address (port ' + esc(location.port) + ') and the editor reopens this draft here. ' +
        'Splice started on another port opens without it, so save a copy now and open that copy there.</p>' +
        '<p class="engine-actions"><button type="button" class="engine-save-copy">Save a copy (.splice.json)…</button></p>' +
        '<p class="engine-status" role="status"></p>';
      banner.querySelector('.engine-save-copy').onclick = () => {
        const status = banner.querySelector('.engine-status');
        Promise.resolve(window.SpliceSession?.saveAs?.('splice')).then(result => {
          if (result !== false) status.textContent = 'Copy saved. Open it with Open project in any Splice window.';
        }, error => { status.textContent = 'Could not save the copy: ' + (error?.message || error); });
      };
    } else {
      banner.innerHTML = '<strong>Splice’s engine restarted</strong>' +
        '<p>For your security this window has to be let in again through the engine’s new one-time launch link. ' +
        'The desktop app does this by itself. With <code>python3 server.py</code>, paste the link it printed ' +
        '(press Enter in its terminal for a new one). Your draft is saved and reopens where you left it.</p>' +
        '<form class="engine-reconnect"><input type="url" name="link" required placeholder="http://127.0.0.1:' + location.port + '/?launch=…" ' +
        'aria-label="New launch link" autocomplete="off" spellcheck="false"><button type="submit">Reconnect</button></form>' +
        '<p class="engine-status" role="status"></p>';
      const form = banner.querySelector('form');
      form.onsubmit = event => {
        event.preventDefault();
        reconnect(form.elements.link.value).catch(error => { banner.querySelector('.engine-status').textContent = error.message; });
      };
    }
    document.body.append(banner);
  }

  const esc = value => String(value ?? '').replace(/[&<>"']/g, c => ({'&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'}[c]));

  // Open a new launch link in this window, after writing the draft. Only this server's own
  // address with a launch code is accepted.
  async function reconnect(text) {
    let link;
    try { link = new URL(String(text).trim()); } catch { throw new Error('Paste the whole link, starting with http://127.0.0.1.'); }
    if (link.origin !== location.origin || link.pathname !== '/' || !/^[A-Za-z0-9_-]{16,}$/.test(link.searchParams.get('launch') || ''))
      throw new Error('That is not this Splice’s launch link: it must start with ' + location.origin + '/?launch=');
    const status = banner?.querySelector('.engine-status');
    if (status) status.textContent = 'Saving the draft and reconnecting…';
    await window.SpliceSession?.flush?.();
    location.replace(link.href);
  }

  // Any request to the server that cannot connect: check now rather than at the next tick.
  window.fetch = (input, init) => {
    const pending = nativeFetch(input, init);
    pending.catch(error => {
      if (error?.name !== 'TypeError') return;
      try { if (new URL(input instanceof Request ? input.url : String(input), location.href).origin !== location.origin) return; } catch { return; }
      check();
    });
    return pending;
  };
  if (window.SpliceAuth?.ready) schedule();
  return {state: () => state, check, reconnect};
})();
