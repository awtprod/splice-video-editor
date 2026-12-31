// Trim mode (T or Shift+T) and keyboard trimming of the selected edit point.
//
// An edit point is a cut on one track: the outgoing clip (A side, ending there) and the incoming
// clip (B side, starting there); either may be missing at a gap. Its edit type says what a trim
// moves:
//   roll        the cut itself: A's Out and B's In together, nothing else moves;
//   ripple out  A's Out, and everything after it on sync-locked tracks follows;
//   ripple in   B's In, and everything after it follows;
//   trim out    A's Out only (into a gap or out of one);
//   trim in     B's In only.
// The trims go through Editor.rollEdit and Editor.trimEdge, so they keep every rule the mouse
// trims keep: a clip on a locked track is never changed (the trim is refused and the track
// named), linked partners at the same edge move with it, and a J- or L-cut partner whose edge is
// elsewhere stays where it is.
//
// The A/B view sits over the program monitor while trim mode is on: the outgoing clip's last frame
// and the incoming clip's first frame, with the edit type and frame buttons. , and . trim one
// frame (Shift: ten), ↑ and ↓ move to the previous and next edit point on the track, T cycles
// the edit type, and Escape or Shift+T leaves. Outside trim mode, Ctrl/Cmd+, and Ctrl/Cmd+. trim
// the edit point selected by clicking a clip edge (Shift: ten frames).
window.SpliceTrim = (() => {
  const editor = window.Editor;
  const TYPES = ['roll', 'ripple-out', 'ripple-in', 'trim-out', 'trim-in'];
  const LABELS = {roll: 'Roll', 'ripple-out': 'Ripple out', 'ripple-in': 'Ripple in', 'trim-out': 'Trim out', 'trim-in': 'Trim in'};
  const HELP = {roll: 'moves the cut: A’s Out and B’s In together', 'ripple-out': 'moves A’s Out; later clips follow',
    'ripple-in': 'moves B’s In; later clips follow', 'trim-out': 'moves A’s Out only', 'trim-in': 'moves B’s In only'};
  let active = false, point = null, view = null, unsubscribe = null, lastShown = '';
  const notify = message => window.SpliceWorkspace?.notify?.(message);
  const esc = value => String(value ?? '').replace(/[&<>"']/g, c => ({'&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'}[c]));
  // Titles share their track's picture lane, as on the timeline.
  const laneOf = clip => (clip.type === 'audio' ? 'audio:' : 'video:') + clip.track;
  const end = clip => clip.start + clip.duration;

  // The clips meeting at `time` on `lane`.
  function sides(project, lane, time) {
    const near = .5 / project.fps;
    let left = null, right = null;
    for (const clip of project.clips) {
      if (laneOf(clip) !== lane) continue;
      if (Math.abs(end(clip) - time) < near) left = clip;
      if (Math.abs(clip.start - time) < near) right = clip;
    }
    return {left, right};
  }
  const cuts = (project, lane) => [...new Set(project.clips.filter(clip => laneOf(clip) === lane)
    .flatMap(clip => [Math.round(clip.start * project.fps), Math.round(end(clip) * project.fps)]))].sort((a, b) => a - b)
    .map(frame => frame / project.fps);
  const defaultType = ({left, right}, type) => {
    if (type && (type === 'roll' ? left && right : type.endsWith('out') ? left : right)) return type;
    return left && right ? 'roll' : left ? 'ripple-out' : 'ripple-in';
  };
  function makePoint(project, lane, time, type) {
    const found = sides(project, lane, time);
    if (!found.left && !found.right) return null;
    return {lane, time, left: found.left?.id || null, right: found.right?.id || null, type: defaultType(found, type)};
  }
  // The edit point to start from: the clip edge selected on the timeline, else the cut nearest the
  // playhead on the selected clip's track (V1 without a selection).
  function initialPoint() {
    const state = editor.get(), project = state.project;
    const edge = window.SpliceWorkspace?.selectedEdit?.();
    const clip = edge && project.clips.find(c => c.id === edge.id);
    if (clip) return makePoint(project, laneOf(clip), edge.edge === 'start' ? clip.start : end(clip));
    const lane = state.selected ? laneOf(state.selected) : project.clips.some(c => laneOf(c) === 'video:1') ? 'video:1' : project.clips[0] && laneOf(project.clips[0]);
    if (!lane) return null;
    const times = cuts(project, lane);
    if (!times.length) return null;
    const nearest = times.reduce((best, t) => Math.abs(t - state.time) < Math.abs(best - state.time) ? t : best, times[0]);
    return makePoint(project, lane, nearest);
  }
  // The point after an edit: the same clips, at where the trimmed side now is.
  function current() {
    if (!point) return null;
    const project = editor.get().project;
    const left = project.clips.find(c => c.id === point.left) || null, right = project.clips.find(c => c.id === point.right) || null;
    if (!left && !right) return null;
    const time = point.type.endsWith('in') ? (right ? right.start : end(left)) : (left ? end(left) : right.start);
    return {...point, left: left?.id || null, right: right?.id || null, leftClip: left, rightClip: right, time};
  }
  function showOnTimeline() {
    const now = current();
    if (!now) { window.SpliceWorkspace?.setSelectedEdit?.(null); return; }
    const edge = now.type.endsWith('in') || !now.left ? {id: now.right, edge: 'start'} : {id: now.left, edge: 'end'};
    window.SpliceWorkspace?.setSelectedEdit?.(edge, now.type, now.type === 'roll' && now.left && now.right ? {id: now.right, edge: 'start'} : null);
  }

  // Trim the edit point by `frames` (negative: earlier), with its edit type.
  function trim(frames, from = active ? current() : selectedPoint()) {
    if (!from) return notify(active ? 'There is no edit point here. Use ↑ and ↓ to choose one.' :
      'Click a clip edge to select an edit point (or press T for trim mode), then trim it with Ctrl/Cmd + , and .');
    const project = editor.get().project, shift = frames / project.fps;
    const {leftClip: left, rightClip: right, type} = from;
    const revision = editor.get().revision;
    try {
      if (type === 'roll') {
        if (!left || !right) throw Error('A roll needs a clip on both sides of the cut. Press T for a ripple or trim.');
        editor.rollEdit(left.id, right.id, right.start + shift);
      } else if (type.endsWith('out')) {
        if (!left) throw Error('There is no outgoing clip at this cut. Press T for an In trim.');
        editor.trimEdge(left.id, 'end', end(left) + shift, {ripple: type === 'ripple-out'});
      } else {
        if (!right) throw Error('There is no incoming clip at this cut. Press T for an Out trim.');
        editor.trimEdge(right.id, 'start', right.start + shift, {ripple: type === 'ripple-in'});
      }
    } catch (error) {
      // A plain trim into the neighbouring clip: say which edit type does that.
      if (/already has a clip there/.test(error.message) && type.startsWith('trim-'))
        notify(type === 'trim-in' ? 'Trim in cannot cover the clip before. Use a roll (T), or a ripple.' :
          'Trim out cannot cover the next clip. Use a roll (T), or a ripple to push it later.');
      else notify(error.message);
      return false;
    }
    if (editor.get().revision === revision) {
      notify(type === 'trim-out' && frames > 0 && right ? 'Trim out cannot cover the next clip. Use a roll, or a ripple to push it later.' :
        type === 'trim-in' && frames < 0 && left ? 'Trim in cannot cover the clip before. Use a roll, or a ripple.' :
        'This edit cannot move further that way: the clip has no more source footage, or would be shorter than a frame.');
      return false;
    }
    const after = active ? current() : null;
    if (after) editor.seek(after.type.endsWith('in') || !after.left ? after.time : Math.max(0, after.time - 1 / project.fps));
    if (active) { showOnTimeline(); render(); }
    return true;
  }
  // Outside trim mode: the clip edge selected on the timeline, as an edit point on that side: a
  // ripple when Ripple is on, else a trim (the mouse's Shift+drag stays the way to roll there).
  function selectedPoint() {
    const edge = window.SpliceWorkspace?.selectedEdit?.();
    const project = editor.get().project, clip = edge && project.clips.find(c => c.id === edge.id);
    if (!clip) return null;
    const ripple = window.SpliceWorkspace?.ripple?.();
    const type = (ripple ? 'ripple-' : 'trim-') + (edge.edge === 'start' ? 'in' : 'out');
    const made = makePoint(project, laneOf(clip), edge.edge === 'start' ? clip.start : end(clip), type);
    if (!made) return null;
    point = made;
    const now = current();
    point = null;
    return now;
  }

  function step(direction) {
    const now = current();
    if (!now) return;
    const project = editor.get().project, times = cuts(project, now.lane);
    const target = direction > 0 ? times.find(t => t > now.time + 1e-6) : times.findLast(t => t < now.time - 1e-6);
    if (target === undefined) return notify(direction > 0 ? 'This is the last edit point on the track.' : 'This is the first edit point on the track.');
    point = makePoint(project, now.lane, target, now.type);
    editor.seek(target);
    showOnTimeline();
    render();
  }
  function cycle(to) {
    const now = current();
    if (!now) return;
    const found = {left: now.leftClip, right: now.rightClip};
    const usable = TYPES.filter(type => type === 'roll' ? found.left && found.right : type.endsWith('out') ? found.left : found.right);
    point.type = to && usable.includes(to) ? to : usable[(usable.indexOf(now.type) + 1) % usable.length];
    showOnTimeline();
    render();
  }

  function enter() {
    if (active) return;
    point = initialPoint();
    if (!point) return notify('Trim mode needs an edit point: add clips to the timeline first.');
    active = true;
    editor.seek(current().time);
    build();
    unsubscribe = editor.subscribe(() => { if (!current()) leave(); else render(); });
    showOnTimeline();
    render();
  }
  function leave() {
    if (!active) return;
    active = false;
    unsubscribe?.(); unsubscribe = null;
    view?.remove(); view = null; lastShown = '';
    window.SpliceWorkspace?.setSelectedEdit?.(window.SpliceWorkspace.selectedEdit?.(), null);
    point = null;
  }

  // The A/B view.
  function build() {
    const area = document.querySelector('.monitor-area');
    view = document.createElement('section');
    view.className = 'trim-view';
    view.setAttribute('aria-label', 'Trim mode');
    view.innerHTML = '<div class="trim-head"><strong>Trim</strong><span class="trim-type"></span><span class="trim-where"></span>' +
      '<button type="button" class="trim-close" aria-label="Leave trim mode (Esc)" title="Leave trim mode (Esc)">×</button></div>' +
      '<div class="trim-sides">' +
      ['out', 'in'].map(side => `<figure class="trim-side trim-${side}" data-side="${side}" tabindex="-1">` +
        `<div class="trim-picture"><video muted playsinline preload="auto"></video><span class="trim-placeholder"></span></div>` +
        `<figcaption><b>${side === 'out' ? 'A · outgoing' : 'B · incoming'}</b><span class="trim-name"></span><span class="trim-tc"></span></figcaption></figure>`).join('') +
      '</div><div class="trim-bar"><div class="trim-steps" role="group" aria-label="Trim by">' +
      [-10, -1, 1, 10].map(n => `<button type="button" data-frames="${n}" title="${n < 0 ? 'Earlier' : 'Later'} ${Math.abs(n)} frame${Math.abs(n) > 1 ? 's' : ''} (${n < 0 ? (Math.abs(n) > 1 ? 'Shift + ,' : ',') : (n > 1 ? 'Shift + .' : '.')})">${n > 0 ? '+' + n : '−' + Math.abs(n)}</button>`).join('') +
      '</div><div class="trim-types" role="radiogroup" aria-label="Edit type">' +
      TYPES.map(type => `<button type="button" role="radio" data-type="${type}" title="${esc(LABELS[type] + ': ' + HELP[type])}">${LABELS[type]}</button>`).join('') +
      '</div><div class="trim-nav"><button type="button" data-step="-1" title="Previous edit point (↑)">↑ Prev</button><button type="button" data-step="1" title="Next edit point (↓)">↓ Next</button></div></div>' +
      '<p class="trim-hint">, · . trim one frame · Shift ten · ↑ ↓ edit points · T edit type · Esc leaves</p>';
    area.append(view);
    view.querySelector('.trim-close').onclick = leave;
    for (const button of view.querySelectorAll('[data-frames]')) button.onclick = () => trim(Number(button.dataset.frames));
    for (const button of view.querySelectorAll('[data-type]')) button.onclick = () => cycle(button.dataset.type);
    for (const button of view.querySelectorAll('[data-step]')) button.onclick = () => step(Number(button.dataset.step));
    // Clicking a side picks that side's trim (the family of the current type).
    for (const side of view.querySelectorAll('[data-side]')) side.onclick = event => {
      if (event.target.closest('button')) return;
      const now = current();
      const family = now?.type === 'roll' ? 'ripple-' : now?.type.split('-')[0] + '-';
      cycle(family + side.dataset.side);
    };
  }
  // A clip's original file and the seconds of it on the frame `local` seconds into the clip.
  function frameOf(clip, local) {
    const project = editor.get().project;
    const resolved = editor.resolveClipMedia(clip, project);
    if (!resolved.item) return null;
    const source = window.SpliceMatchFrame.sourceAt(clip, local) + resolved.inShift - (resolved.angle ? resolved.minTime : 0);
    return {item: resolved.item, seconds: Math.max(0, source)};
  }
  function paintSide(figure, clip, local) {
    const video = figure.querySelector('video'), placeholder = figure.querySelector('.trim-placeholder');
    const project = editor.get().project, fps = project.fps;
    figure.querySelector('.trim-name').textContent = clip ? (clip.title || project.media.find(m => m.id === clip.mediaId)?.name || 'Title') : 'Gap';
    figure.querySelector('.trim-tc').textContent = clip ? editor.sequenceTimecode(clip.start + local) : '';
    figure.classList.toggle('is-gap', !clip);
    const found = clip && clip.type === 'video' ? frameOf(clip, local) : null;
    const blocked = found && window.SpliceIngest?.blocks?.(found.item.src);
    const show = found && found.item.src && !found.item.offline && !blocked && !found.item.still;
    video.hidden = !show;
    placeholder.textContent = !clip ? 'Gap' : clip.type === 'title' ? 'Title: ' + (clip.title || '') : clip.type === 'audio' ? 'Sound' :
      found?.item.offline ? 'Offline' : blocked ? 'Building proxy' : found?.item.still ? 'Still' : !found ? 'No source' : '';
    if (!show) { video.removeAttribute('src'); return; }
    const seconds = Math.round(found.seconds * (found.item.fps || fps) + 1e-6) / (found.item.fps || fps) + 1e-4;
    if (video.getAttribute('src') !== found.item.src) { video.src = found.item.src; video.addEventListener('loadedmetadata', () => { video.currentTime = seconds; }, {once: true}); }
    else if (Math.abs(video.currentTime - seconds) > 1e-3) video.currentTime = seconds;
  }
  function render() {
    if (!view) return;
    const now = current();
    if (!now) return;
    const project = editor.get().project, fps = project.fps;
    const key = JSON.stringify([editor.get().revision, now.type, now.left, now.right, now.time]);
    if (key === lastShown) return;
    lastShown = key;
    view.dataset.type = now.type;
    view.querySelector('.trim-type').textContent = LABELS[now.type];
    view.querySelector('.trim-type').title = HELP[now.type];
    const track = now.lane.startsWith('audio') ? 'A' + Math.abs(Number(now.lane.split(':')[1])) : 'V' + now.lane.split(':')[1];
    view.querySelector('.trim-where').textContent = track + ' · cut at ' + editor.sequenceTimecode(now.time);
    for (const button of view.querySelectorAll('[data-type]')) {
      const type = button.dataset.type;
      button.setAttribute('aria-checked', String(type === now.type));
      button.disabled = !(type === 'roll' ? now.leftClip && now.rightClip : type.endsWith('out') ? now.leftClip : now.rightClip);
    }
    const left = now.leftClip, right = now.rightClip;
    paintSide(view.querySelector('.trim-out'), left, left ? left.duration - 1 / fps : 0);
    paintSide(view.querySelector('.trim-in'), right, 0);
    view.querySelector('.trim-out').classList.toggle('is-trimmed', now.type === 'roll' || now.type.endsWith('out'));
    view.querySelector('.trim-in').classList.toggle('is-trimmed', now.type === 'roll' || now.type.endsWith('in'));
  }

  // A clip edge clicked while trim mode is on: that cut becomes the edit point.
  function retarget() {
    if (!active) return;
    const next = initialPoint();
    if (!next) return;
    point = next;
    showOnTimeline();
    render();
  }

  return {enter, leave, retarget, toggle: () => active ? leave() : enter(), active: () => active, trim, step, cycle,
    point: () => { const now = current(); return now && {lane: now.lane, time: now.time, left: now.left, right: now.right, type: now.type}; },
    TYPES, LABELS};
})();
