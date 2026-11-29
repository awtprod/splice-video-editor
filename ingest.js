// Background ingest: edit proxies build on the server (proxy_jobs.py) while the clips are
// already in the project and editable.
//
// * A linked source that needs a proxy keeps its original as `src`, with `proxyPending` set
//   (media-store.js). This queues it, polls the queue while anything builds, and swaps the
//   proxy in when it is ready: only the media item's `src` changes, so clips, marks, selection,
//   the playhead and undo history are untouched (an undo that brings back the pending item is
//   swapped again). The item is not written to: a copy with the new `src` takes its place in
//   every state that holds it (patchMedia), because the editor's checks trust committed items.
// * Until then every preview plays the original only where the browser decodes it and it may be
//   shown as it is (playsOriginal: never an HDR original, whose PQ/HLG picture untone-mapped would
//   mislead). Otherwise no <video> loads it: the program monitor shows a "building proxy" notice
//   with the job's progress, the Source monitor and the multicam angle viewers show a waiting
//   picture and switch to the proxy when it lands. They all ask blocks()/previewSrc().
// * The Media panel shows a badge per source (queued, %, failed) with cancel and retry, and the
//   Proxies button opens the whole queue: cancel all, retry, and the ingest concurrency setting.
// * Camera RAW is queued the same way (its default proxy). A clip's own RAW settings get a proxy
//   of their own through queueRaw (media-store.js prepareRawPreview); changing them again cancels
//   the stale one. Those jobs are listed in the Proxies window too.
// * Exports read the originals and never wait for any of this.
window.SpliceIngest = (() => {
  const jobs = new Map();          // original src -> job, as the server last reported it
  const previews = new Map();      // job id -> {job, listeners}: RAW proxies for a clip's own settings
  const requested = new Set();     // originals already sent to the queue by this window
  let settings = null, timer = null, polling = false, dialog = null;
  const localMedia = src => /^\/media\/(?:linked\/)?[a-f0-9]{32}\/[^/]+$/.test(src || '');
  const canHevc = (() => {
    try { return document.createElement('video').canPlayType('video/mp4; codecs="hvc1.1.6.L93.B0"') === 'probably'; }
    catch { return false; }
  })();
  // Sources a <video> decoded with no picture (an HEVC the platform cannot decode, say).
  const noPicture = new Set();
  // The card picture of a source whose picture cannot play yet. Without it the Media panel would
  // load the original into a <video> for a thumbnail, and the browser would stream the whole
  // camera file for a picture it cannot decode, holding connections the editor's requests need.
  const WAITING_THUMB = 'data:image/svg+xml,' + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 160 90">' +
    '<rect width="160" height="90" fill="#202520"/><rect x="58" y="29" width="44" height="32" rx="3" fill="none" stroke="#6f7c6d" stroke-width="3"/>' +
    '<path d="M74 37v16l13-8z" fill="#6f7c6d"/></svg>');
  // Called as a pending item is made (media-store.js): no thumbnail from an undecodable original.
  function prepare(item) {
    if (item?.proxyPending && !item.thumb && !playsOriginal(item)) { item.thumb = WAITING_THUMB; item.thumbWaiting = true; }
    return item;
  }

  async function api(url, body) {
    const response = await fetch(url, body === undefined ? {signal: AbortSignal.timeout(30000)} :
      {method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify(body), signal: AbortSignal.timeout(60000)});
    const data = await response.json().catch(() => ({}));
    if (!response.ok) throw Error(data.error || 'Request failed (' + response.status + ')');
    return data;
  }
  const originalOf = item => item?.originalSrc || item?.src;

  // Whether the browser plays this source's original while its proxy builds: its sound (an audio
  // clip) or its picture and sound (a video clip).
  function playsOriginal(item, soundOnly = false) {
    if (!item) return false;
    if (soundOnly) return item.browserAudio !== false;
    // HDR is graded through its tone-mapped Rec.709 proxy; the raw PQ/HLG picture would mislead.
    if (item.hdr || noPicture.has(originalOf(item))) return false;
    if (item.browserPlayable !== false) return true;
    return item.videoCodec === 'hevc' && canHevc && item.browserAudio !== false;
  }

  // The originals that no preview may load now: those of pending sources whose original must not
  // play (an HDR original, an undecodable picture). Keyed by URL, so copies of a source's URL
  // (subclips, multicam clips, a Source monitor's own copy) are covered too. Rebuilt on every
  // project change and every swap.
  let blockedCache = null;
  function blocked() {
    if (blockedCache) return blockedCache;
    const picture = new Set(), sound = new Set();
    if (!window.Editor?.get()?.project) return {picture, sound};  // not cached: no project yet
    for (const item of pendingItems()) {
      const src = originalOf(item);
      if (!playsOriginal(item)) picture.add(src);
      if (!playsOriginal(item, true)) sound.add(src);
    }
    return blockedCache = {picture, sound};
  }
  // Whether `src` is an original that must not be loaded by a preview element (soundOnly: an
  // <audio> element, which decodes no picture).
  function blocks(src, soundOnly = false) {
    if (!src) return false;
    return blocked()[soundOnly ? 'sound' : 'picture'].has(src);
  }
  // What a preview of `item` may load: its src, or '' while that is an original that must not play.
  function previewSrc(item, soundOnly = false) {
    const src = item?.src || '';
    if (!src || (item.proxyPending && !item.offline && !playsOriginal(item, soundOnly))) return '';
    return blocks(src, soundOnly) ? '' : src;
  }

  function mediaLists(project) {
    const lists = [], seen = new Set();
    const visit = sequence => {
      if (!sequence || seen.has(sequence) || !Array.isArray(sequence.media)) return;
      seen.add(sequence); lists.push(sequence.media);
      for (const item of sequence.media) if (item?.nestedProject) visit(item.nestedProject);
    };
    visit(project);
    return lists;
  }
  function pendingItems(project = window.Editor?.get().project) {
    const out = [];
    for (const media of mediaLists(project)) for (const item of media) if (item?.proxyPending && !item.offline) out.push(item);
    return out;
  }
  const pendingCount = () => new Set(pendingItems().map(originalOf)).size;

  // Apply `patches` (media item -> fields; undefined removes a field) to the current project.
  // Items are never written to: a top-level item is replaced through Editor.replaceMedia (in every
  // undo state that shares it too), and an item inside a nested sequence by replacing the nesting
  // item with a copy whose nested project holds the new item. Returns the new objects by old item.
  function patchMedia(patches) {
    const made = new Map();
    const project = window.Editor?.get().project;
    if (!patches.size || !project) return made;
    const copy = (item, patch) => {
      const next = {...item};
      for (const key in patch) if (patch[key] === undefined) delete next[key]; else next[key] = patch[key];
      made.set(item, next);
      return next;
    };
    // The fields to change on `item`, its nested sequence's items included (null: none).
    const seen = new Set();
    const patchFor = item => {
      let patch = patches.get(item) || null;
      const inner = item?.nestedProject;
      if (inner && !seen.has(inner) && Array.isArray(inner.media)) {
        seen.add(inner);
        let media = null;
        inner.media.forEach((child, index) => {
          const change = patchFor(child);
          if (change) (media ||= [...inner.media])[index] = copy(child, change);
        });
        if (media) patch = {...patch, nestedProject: {...inner, media}};
      }
      return patch;
    };
    for (const item of [...project.media]) {
      const patch = patchFor(item);
      if (patch) made.set(item, window.Editor.replaceMedia(item, patch));
    }
    return made;
  }

  // Swap every ready proxy into the items still playing their original.
  function apply() {
    const project = window.Editor?.get().project;
    if (!project) return;
    const patches = new Map(), swapped = [];
    for (const media of mediaLists(project)) {
      const byId = new Map(media.map(item => [item.id, item]));
      for (const item of media) {
        if (!item?.proxyPending) continue;
        const job = jobs.get(originalOf(item));
        if (job?.state !== 'ready' || !localMedia(job.result)) continue;
        const original = originalOf(item);
        patches.set(item, {originalSrc: original, src: job.result, proxyPending: undefined,
          ...(item.thumbWaiting ? {thumb: undefined, thumbWaiting: undefined} : {})});
        swapped.push(item);
        // Subclips and multicam clips carry a copy of their source's playback URL.
        for (const other of media) {
          if (other !== item && other.src === original && (other.parentMediaId || other.multicam) &&
              (!other.parentMediaId || byId.has(other.parentMediaId))) patches.set(other, {...patches.get(other), src: job.result});
        }
      }
    }
    if (!swapped.length) return;
    const made = patchMedia(patches);
    blockedCache = null;
    window.SpliceMedia?.rememberMany?.(swapped.map(item => made.get(item) || item)).catch(() => {});
    window.Editor.refreshMedia();
  }

  async function enqueue(items) {
    const sources = [...new Set(items.map(originalOf).filter(src => localMedia(src) && !requested.has(src)))];
    if (!sources.length) return;
    sources.forEach(src => requested.add(src));
    try {
      const result = await api('/api/ingest/enqueue', {sources});
      settings = result.settings || settings;
      for (const job of result.jobs || []) {
        if (job.preview) continue;
        if (job.state === 'none') {
          // The server needs no proxy for it after all (an older project's flag): play the original.
          patchMedia(new Map(pendingItems().filter(item => originalOf(item) === job.src).map(item => [item, {proxyPending: undefined}])));
          continue;
        }
        jobs.set(job.src, job);
      }
    } catch (error) {
      sources.forEach(src => requested.delete(src));
      console.warn('Proxy queue unavailable', error);
    }
    update();
    schedule();
  }

  // A RAW proxy with a clip's own settings: `entry` is {src, rawSettings, audioStream, replaces}.
  // `listener(job)` hears every change of the job (queued, running with progress, ready, failed,
  // cancelled, retried). Resolves with the job once queued.
  async function queueRaw(entry, listener) {
    const result = await api('/api/ingest/enqueue', {sources: [entry]});
    settings = result.settings || settings;
    const job = result.jobs?.[0];
    if (!job?.id) throw Error(job?.error || 'This source needs no Camera RAW proxy');
    const record = previews.get(job.id) || {job, listeners: new Set()};
    record.job = job;
    if (listener) record.listeners.add(listener);
    previews.set(job.id, record);
    for (const update of result.jobs.slice(1)) notePreview(update);
    record.listeners.forEach(call => call(job));
    update();
    schedule(300);
    return job;
  }
  function notePreview(job) {
    const record = previews.get(job?.id);
    if (!record) return;
    const before = record.job;
    record.job = job;
    if (before.state !== job.state || before.progress !== job.progress || before.result !== job.result || before.error !== job.error)
      record.listeners.forEach(call => call(job));
  }
  const allJobs = () => {
    const out = new Map([...jobs.values()].map(job => [job.id, job]));
    for (const {job} of previews.values()) if (!out.has(job.id)) out.set(job.id, job);
    return [...out.values()];
  };

  function schedule(delay = 1000) {
    if (timer || polling) return;
    const active = allJobs().some(job => ['queued', 'running', 'cancelling'].includes(job.state));
    if (!active) return;
    timer = setTimeout(poll, delay);
  }
  async function poll() {
    timer = null; polling = true;
    try {
      const result = await api('/api/ingest/jobs');
      settings = result.settings || settings;
      const bySrc = new Map((result.jobs || []).filter(job => !job.preview).map(job => [job.src, job]));
      for (const src of jobs.keys()) if (bySrc.has(src)) jobs.set(src, bySrc.get(src));
      for (const [src, job] of bySrc) if (!jobs.has(src) && requested.has(src)) jobs.set(src, job);
      for (const job of result.jobs || []) notePreview(job);
    } catch (error) {
      console.warn('Proxy queue unavailable', error);
    } finally { polling = false; }
    update();
    schedule();
  }

  async function act(route, body) {
    const result = await api(route, body);
    settings = result.settings || settings;
    for (const job of result.jobs || []) {
      if (!job.preview && jobs.has(job.src)) jobs.set(job.src, job);
      notePreview(job);
    }
    update();
    schedule(300);
    return result;
  }
  const cancel = ids => act('/api/ingest/cancel', ids === 'all' ? {all: true} : {ids});
  // Cancel clip-settings proxies that newer settings replaced (never a source's default proxy).
  const supersede = ids => act('/api/ingest/cancel', {ids, superseded: true});
  const retry = ids => act('/api/ingest/retry', {ids});

  // -- views ----------------------------------------------------------------------------------
  const percent = job => Math.floor(100 * (job?.progress || 0));
  function label(job) {
    if (!job) return 'Proxy queued';
    return {queued: 'Proxy queued', running: `Proxy ${percent(job)}%`, cancelling: 'Cancelling…',
            failed: 'Proxy failed', cancelled: 'Proxy cancelled', ready: 'Proxy ready'}[job.state] || 'Proxy';
  }
  function element(tag, props = {}, ...children) {
    const node = Object.assign(document.createElement(tag), props);
    node.append(...children);
    return node;
  }
  // Controls inside a media card (itself a button): act without selecting or dragging the card.
  function control(text, title, action) {
    const node = element('span', {className: 'proxy-action', textContent: text, title, role: 'button', tabIndex: 0});
    node.setAttribute('aria-label', title);
    const run = event => { event.preventDefault(); event.stopPropagation(); action().catch(error => window.alert(error.message)); };
    node.addEventListener('click', run);
    node.addEventListener('keydown', event => { if (event.key === 'Enter' || event.key === ' ') run(event); });
    for (const type of ['pointerdown', 'mousedown', 'dblclick', 'dragstart']) node.addEventListener(type, event => event.stopPropagation());
    return node;
  }
  function badgeFor(item) {
    const job = jobs.get(originalOf(item));
    const badge = element('span', {className: 'proxy-badge'});
    badge.dataset.state = job?.state || 'queued';
    badge.dataset.key = (job?.state || 'queued') + ':' + percent(job) + ':' + (job?.error || '');
    badge.title = job?.state === 'failed' ? SpliceErrors.text(job.error, 'proxy') + (job.error ? '\nDetails: ' + job.error : '') : playsOriginal(item) ?
      'Building an edit proxy; the original plays until it is ready' : 'Building an edit proxy; the picture appears when it is ready';
    const bar = element('span', {className: 'proxy-bar'});
    bar.style.setProperty('--progress', percent(job) + '%');
    badge.append(bar, element('span', {className: 'proxy-label', textContent: label(job)}));
    if (job && ['queued', 'running'].includes(job.state)) badge.append(control('×', 'Cancel this proxy', () => cancel([job.id])));
    if (job && ['failed', 'cancelled'].includes(job.state)) badge.append(control('↻', 'Retry this proxy', () => retry([job.id])));
    return badge;
  }
  function decorate() {
    const body = document.getElementById('library-body');
    const project = window.Editor?.get().project;
    if (!body || !project) return;
    const byId = new Map(project.media.map(item => [item.id, item]));
    for (const card of body.querySelectorAll('[data-media]')) {
      const item = byId.get(card.dataset.media);
      const old = card.querySelector(':scope .proxy-badge');
      if (!item?.proxyPending) { old?.remove(); continue; }
      const fresh = badgeFor(item);
      if (old?.dataset.key === fresh.dataset.key) continue;
      const host = card.querySelector('.media-thumb') || card;
      old ? old.replaceWith(fresh) : host.append(fresh);
    }
    const button = document.getElementById('proxy-queue');
    if (button) {
      const all = allJobs();
      const building = all.filter(job => ['queued', 'running', 'cancelling'].includes(job.state)).length;
      const failed = all.filter(job => job.state === 'failed').length;
      button.hidden = !all.length;
      button.textContent = building ? `Proxies ${building}` : failed ? `Proxies · ${failed} failed` : 'Proxies';
      button.classList.toggle('proxy-failed', !building && failed > 0);
    }
  }
  function placeholder(state = window.Editor?.get()) {
    const node = document.getElementById('proxy-placeholder');
    if (!node || !state) return;
    const clip = state.activeClip;
    const item = clip && (window.Editor.resolveClipMedia?.(clip)?.item || state.project.media.find(m => m.id === clip.mediaId));
    const waiting = item?.proxyPending && !playsOriginal(item);
    node.hidden = !waiting;
    if (!waiting) return;
    const job = jobs.get(originalOf(item));
    const text = job?.state === 'failed' ? `${item.name}: ${SpliceErrors.text(job.error, 'proxy')} Retry it from the Media panel (Details: Proxies above the bin).` :
      job?.state === 'cancelled' ? `The proxy for ${item.name} was cancelled. Retry it from the Media panel to see this picture.` :
      job?.state === 'running' ? `Building proxy for ${item.name} · ${percent(job)}%` : `Proxy for ${item.name} is queued`;
    const message = node.querySelector('.proxy-placeholder-text');
    if (message && message.textContent !== text) message.textContent = text;
    node.querySelector('.proxy-bar')?.style.setProperty('--progress', percent(job) + '%');
  }
  // Shown in the source monitor for a source whose picture is not playable yet.
  function sourceNotice(item) {
    if (!item?.proxyPending || playsOriginal(item)) return '';
    const job = jobs.get(originalOf(item));
    return job?.state === 'running' ? `Building proxy · ${percent(job)}%. The picture appears when it is ready; marks and edits work now.` :
      'The proxy is queued. The picture appears when it is ready; marks and edits work now.';
  }

  function openQueue() {
    dialog?.close();
    dialog = element('dialog', {className: 'studio-dialog splice-proxies'});
    dialog.setAttribute('aria-label', 'Proxies');
    const list = element('ul', {className: 'proxy-list', id: 'proxy-list'});
    const concurrency = element('input', {type: 'number', id: 'ingest-concurrency', min: 1, step: 1});
    const message = element('p', {className: 'link-message', role: 'status'});
    const cancelAll = element('button', {type: 'button', id: 'proxy-cancel-all', textContent: 'Cancel all'});
    const retryFailed = element('button', {type: 'button', id: 'proxy-retry-failed', textContent: 'Retry failed'});
    const close = element('button', {type: 'button', className: 'primary', textContent: 'Close'});
    dialog.append(element('h2', {textContent: 'Proxies'}),
      element('p', {className: 'link-note', textContent: 'Edit proxies build in the background at low priority. Clips are editable now; ' +
        'the original plays until its proxy is ready where the browser can decode it. Exports always read the originals.'}),
      list, element('label', {className: 'proxy-setting'}, 'Ingest concurrency (proxies at once) ', concurrency), message,
      element('footer', {}, retryFailed, cancelAll, close));
    const render = () => {
      if (!dialog?.open) return;
      const all = allJobs();
      list.replaceChildren(...all.map(job => {
        const row = element('li', {className: 'proxy-row'});
        row.dataset.state = job.state; row.dataset.id = job.id;
        const bar = element('span', {className: 'proxy-bar'});
        bar.style.setProperty('--progress', percent(job) + '%');
        const name = (job.name || job.src) + (job.preview ? ' · clip RAW settings' : '');
        row.append(element('span', {className: 'proxy-name', textContent: name, title: job.src}), bar,
                   job.state === 'failed' ? element('span', {className: 'proxy-state is-failed'}, SpliceErrors.node(job.error, 'proxy')) :
                     element('span', {className: 'proxy-state', textContent: label(job)}));
        if (['queued', 'running'].includes(job.state))
          row.append(element('button', {type: 'button', className: 'proxy-cancel', textContent: 'Cancel', onclick: () => cancel([job.id]).catch(e => { message.textContent = e.message; })}));
        if (['failed', 'cancelled'].includes(job.state))
          row.append(element('button', {type: 'button', className: 'proxy-retry', textContent: 'Retry', onclick: () => retry([job.id]).catch(e => { message.textContent = e.message; })}));
        return row;
      }));
      if (!all.length) list.append(element('li', {className: 'proxy-empty', textContent: 'No proxies are building.'}));
      cancelAll.disabled = !all.some(job => ['queued', 'running'].includes(job.state));
      retryFailed.disabled = !all.some(job => ['failed', 'cancelled'].includes(job.state));
      if (settings && document.activeElement !== concurrency) {
        concurrency.max = settings.maxConcurrency; concurrency.value = settings.concurrency;
      }
    };
    dialog.renderQueue = render;
    concurrency.onchange = async () => {
      try {
        settings = await api('/api/ingest/settings', {concurrency: Number(concurrency.value)});
        message.textContent = `Up to ${settings.concurrency} at once, ${settings.threadsPerJob} encoder threads each.`;
      } catch (error) { message.textContent = error.message; }
    };
    cancelAll.onclick = () => cancel('all').catch(error => { message.textContent = error.message; });
    retryFailed.onclick = () => retry(allJobs().filter(job => ['failed', 'cancelled'].includes(job.state)).map(job => job.id))
      .catch(error => { message.textContent = error.message; });
    close.onclick = () => dialog.close();
    dialog.addEventListener('close', () => { dialog.remove(); dialog = null; });
    document.body.append(dialog);
    dialog.showModal();
    api('/api/ingest/settings').then(value => { settings = value; render(); }).catch(() => {});
    render();
    return dialog;
  }

  function update() {
    apply();
    decorate();
    placeholder();
    dialog?.renderQueue?.();
  }

  // Watch the project for sources that need a proxy (new imports, relinks, reopened projects).
  let seenProject = null, seenRevision = -1, seenLength = -1;
  function watch(state) {
    blockedCache = null;
    placeholder(state);
    const project = state.project;
    if (project === seenProject && state.revision === seenRevision && project.media.length === seenLength) return;
    seenProject = project; seenRevision = state.revision; seenLength = project.media.length;
    const pending = pendingItems(project);
    pending.forEach(prepare);
    if (pending.length) enqueue(pending);
    apply();
    decorate();
  }
  function start() {
    if (!window.Editor) return;
    window.Editor.subscribe(watch);
    watch(window.Editor.get());
    const body = document.getElementById('library-body');
    if (body) new MutationObserver(() => decorate()).observe(body, {childList: true, subtree: true});
    document.getElementById('proxy-queue')?.addEventListener('click', openQueue);
    // A <video> that decodes a pending source's sound but no picture: wait for its proxy instead.
    document.addEventListener('loadeddata', event => {
      const video = event.target;
      if (!(video instanceof HTMLVideoElement) || video.videoWidth) return;
      const src = video.getAttribute('src');
      const item = pendingItems().find(entry => originalOf(entry) === src && entry.type === 'video');
      if (item && !noPicture.has(src)) { noPicture.add(src); blockedCache = null; window.Editor.refreshMedia(); }
    }, true);
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', start); else start();
  return {playsOriginal, blocks, previewSrc, prepare, pendingCount, sourceNotice, openQueue, cancel, retry, jobs, poll, enqueue,
          queueRaw, supersede, previews};
})();
