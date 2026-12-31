/* Seeded random edits on a mixed timeline. After every edit the timeline as it was redrawn
 * (clip nodes kept between repaints) must equal a timeline drawn from nothing for the same
 * state: every clip node's classes, style, title, data and markup, the lane surfaces, the clip
 * order within each lane (time order: the Tab order), the track heads and the ruler markers.
 * The fresh drawing is the workspace's own pointercancel path (it drops every kept node), then a
 * resize so the speed-ramp ticks are painted on the new nodes.
 * SPLICE_FUZZ_SEED and SPLICE_FUZZ_OPS choose another run; SPLICE_FUZZ_LOG=1 lists every edit. */
const assert = require('node:assert/strict');
const path = require('node:path');
const {root, startSplice, openPage} = require('./browser-harness.cjs');

const SEED = Number(process.env.SPLICE_FUZZ_SEED || 5), OPS = Number(process.env.SPLICE_FUZZ_OPS || 180);
let seed = SEED * 7919 + 13;
const rnd = () => { seed = (seed * 16807) % 2147483647; return seed / 2147483647; };
const pick = list => list[Math.floor(rnd() * list.length)];
const frames = (page, n = 3) => page.evaluate(n => new Promise(resolve => {
  let left = n; const step = () => (--left ? requestAnimationFrame(step) : resolve()); requestAnimationFrame(step);
}), n);

// Thumbnails and nested-sequence previews arrive on their own; a comparison waits for them so
// one arriving between the two drawings is not reported as a difference.
async function settle(page) {
  await page.waitForFunction(() => !window.SpliceWorkspace.thumbnailsPending() &&
    !Editor.get().project.media.some(item => item.proxyState === 'preparing'), null, {timeout: 30000});
  await frames(page);
}

function serialise(page) {
  return page.evaluate(() => {
    const strip = html => html.replace(/<canvas([^>]*)>/g, (m, a) => '<canvas' + a.replace(/\s(width|height)="\d+"/g, '') + '>');
    const classes = node => [...node.classList].sort().join(' ');
    // Clips are drawn some way either side of the view, and that margin moves only when a scroll
    // nears its edge: a clip drawn in only one of the two drawings counts only if it is in view.
    const scroller = document.getElementById('track-scroll'), from = scroller.scrollLeft, to = from + scroller.clientWidth;
    const inView = node => { const left = parseFloat(node.style.left), width = parseFloat(node.style.width) || 0; return left <= to && left + width >= from; };
    const out = {lanes: {}, order: [], surface: document.getElementById('timeline-surface').style.width,
      heads: [...document.querySelectorAll('#track-heads .track-head')].map(h => h.className + '|' + h.style.cssText + '|' + h.textContent).join('\n'),
      markers: [...document.querySelectorAll('#time-ruler .edit-marker')].filter(inView).map(m => m.style.cssText + '|' + m.title).join('\n')};
    for (const lane of document.querySelectorAll('#track-lanes > *')) {
      const key = lane.dataset.kind + ':' + lane.dataset.track, order = [], layers = [], kids = {}, shown = [], seen = {};
      let clipAfterLayer = false;
      out.order.push(key);
      for (const child of lane.children) {
        if (child.classList.contains('timeline-clip')) {
          if (layers.length) clipAfterLayer = true;
          const id = 'clip:' + child.dataset.clip;
          order.push(id);
          if (inView(child)) shown.push(id);
          kids[id] = [classes(child), child.style.cssText, child.title, JSON.stringify({...child.dataset}), strip(child.innerHTML)].join('|');
        } else {
          // The density strip and automation span the drawn margin: compare that they are there.
          const base = '~' + child.tagName + '.' + classes(child); seen[base] = (seen[base] || 0) + 1;
          layers.push(base + '#' + seen[base]);
        }
      }
      out.lanes[key] = {classes: classes(lane), style: lane.style.cssText, order, layers, kids, shown, clipAfterLayer};
    }
    return out;
  });
}

function differences(kept, fresh) {
  const problems = [];
  for (const field of ['surface', 'heads', 'markers']) if (kept[field] !== fresh[field]) problems.push(field);
  if (kept.order.join() !== fresh.order.join()) problems.push('lane order ' + kept.order + ' / ' + fresh.order);
  for (const key of new Set([...Object.keys(kept.lanes), ...Object.keys(fresh.lanes)])) {
    const a = kept.lanes[key], b = fresh.lanes[key];
    if (!a || !b) { problems.push('lane ' + key + (a ? ' not in the fresh drawing' : ' missing')); continue; }
    if (a.classes !== b.classes || a.style !== b.style) problems.push('lane ' + key + ': ' + a.classes + ' ' + a.style + ' / ' + b.classes + ' ' + b.style);
    for (const id of new Set([...a.shown, ...b.shown])) if (!(id in a.kids) || !(id in b.kids))
      problems.push(key + ' ' + id + (id in a.kids ? ' is not in the fresh drawing' : ' was not drawn'));
    for (const id of Object.keys(a.kids)) if (id in b.kids && a.kids[id] !== b.kids[id])
      problems.push(key + ' ' + id + ': ' + a.kids[id].slice(0, 300) + ' / ' + b.kids[id].slice(0, 300));
    // Clip nodes in both drawings come in the same (time) order; then the strips and automation.
    const both = list => list.filter(id => id in a.kids && id in b.kids).join();
    if (both(a.order) !== both(b.order)) problems.push(key + ' node order ' + both(a.order) + ' / ' + both(b.order));
    if (a.layers.join() !== b.layers.join()) problems.push(key + ' layers ' + a.layers + ' / ' + b.layers);
    if (a.clipAfterLayer !== b.clipAfterLayer) problems.push(key + ' a clip node after the strips');
  }
  return problems;
}

// 36 linked camera clips on V1/A1 with gaps, scattered V2 clips (one-frame, labelled, disabled,
// with camera sound), titles on V3, music on A2, markers, a multicam clip, a nested sequence
// and a speed ramp.
async function build(page) {
  const files = ['ridge.mp4', 'lake.mp4', 'forest.mp4', 'valley.mp4', 'score.wav'].map(name => path.join(root, 'assets', name));
  await page.evaluate(() => SpliceSession.newProject({name: 'Fuzz', width: 1920, height: 1080, fps: 25}));
  await page.locator('#media-input').setInputFiles(files);
  await page.waitForFunction(n => Editor.get().project.media.length >= n, files.length, {timeout: 30000});
  return page.evaluate(() => {
    const p0 = Editor.get().project, fps = p0.fps;
    const videos = p0.media.filter(m => m.type === 'video'), music = p0.media.find(m => m.type === 'audio');
    let s = 11; const r = () => { s = (s * 16807) % 2147483647; return s / 2147483647; };
    const color = {brightness: 100, contrast: 100, saturation: 100};
    Editor.editProject(p => {
      let t = 0;
      for (let i = 0; i < 36; i++) {
        const m = videos[i % videos.length], length = 25 + Math.floor(r() * 100), duration = length / fps;
        const first = Math.floor(r() * Math.max(1, (m.duration || 5) * fps - length - 1));
        const base = {mediaId: m.id, start: t, duration, in: Math.max(0, first) / fps, title: '', volume: 100, transition: 'none', linkGroup: 'g' + i};
        p.clips.push({...base, id: 'v' + i, type: 'video', track: 1, color: {...color}, embeddedAudio: false});
        p.clips.push({...base, id: 'a' + i, type: 'audio', track: -1});
        t += duration + (i % 7 === 3 ? 1 : 0);
      }
      let u = 0.4;
      for (let i = 0; i < 22; i++) {
        const m = videos[(i + 1) % videos.length], length = i % 6 === 5 ? 1 : 20 + Math.floor(r() * 60);
        const clip = {id: 'w' + i, mediaId: m.id, type: 'video', track: 2, start: u, duration: length / fps, in: 0, title: '', volume: 100,
          transition: 'none', color: {...color}, embeddedAudio: i % 5 === 1};
        if (i % 4 === 2) clip.colorLabel = 'red';
        if (i % 9 === 4) clip.enabled = false;
        p.clips.push(clip);
        u += length / fps + .4 + r() * 2;
      }
      for (let i = 0; i < 10; i++) p.clips.push({id: 't' + i, mediaId: null, type: 'title', track: 3, start: i * 9 + 2, duration: 3, in: 0,
        title: 'Lower third ' + i, color: {...color}, volume: 100, transition: 'none'});
      for (let i = 0; i < 8; i++) p.clips.push({id: 's' + i, mediaId: music.id, type: 'audio', track: -2, start: i * 12,
        duration: Math.min(8, music.duration || 8), in: 0, volume: 80, transition: 'none'});
      p.markers = Array.from({length: 12}, (_, i) => ({id: 'm' + i, name: 'Note ' + i, time: Math.round(i * 7.3 * fps) / fps}));
    });
    const multicam = SpliceMulticam.createMulticam({name: 'MC', angleMediaIds: videos.slice(0, 2).map(m => m.id), syncMethod: 'start', audioMode: 'follow'});
    Editor.seek(Editor.get().project.duration + 2);
    Editor.addToTimeline(multicam.id);
    SpliceNested.nestSelection(['w2', 'w3'], {name: 'Fuzz Nest'});
    Editor.editProject(p => {
      const clip = p.clips.find(c => c.id === 'w6'), ramp = SpliceEffects.presetRamp('speedUp', clip.duration);
      clip.keyframes = {...(clip.keyframes || {}), speed: ramp.keys}; clip.duration = Math.round(ramp.duration * fps) / fps;
    });
    return Editor.get().project.clips.length;
  });
}

const keys = ['w', 'q', 'Alt+ArrowRight', 'Alt+ArrowLeft', 'Alt+Shift+ArrowRight', 'Control+Alt+ArrowRight', 'Control+Alt+ArrowLeft',
  'Alt+Period', 'Alt+Comma', 's', 'Delete', 'Shift+Delete', 'Control+z', 'Control+z', 'Control+Shift+z', 'Shift+E', 'r', 'Control+l',
  'Control+Shift+l', 'a', 'Shift+A', 'm', 'Equal', 'Minus', 'ArrowUp', 'ArrowDown', 'Control+ArrowRight', 'Control+Shift+ArrowLeft',
  '1', '2', 'Shift+1', 'Control+Shift+k', 'Control+c', 'Control+v', 'n'];

// Edits through the editor's API, chosen with the run's random numbers.
function apiEdit(page, kind) {
  return page.evaluate(({kind, r}) => {
    const state = Editor.get(), p = state.project, fps = p.fps, clips = p.clips;
    const rand = i => r[i % r.length], any = (i = 0) => clips[Math.floor(rand(i) * clips.length)], sel = state.selected || any(1);
    const isNest = c => p.media.find(m => m.id === c.mediaId)?.nestedProject, isMulticam = c => p.media.find(m => m.id === c.mediaId)?.multicam;
    const nextTo = a => clips.find(b => b.id !== a.id && b.type === a.type && b.track === a.track && Math.abs(a.start + a.duration - b.start) < .02);
    switch (kind) {
      case 'select': { const c = any(); Editor.select(c.id); return 'select ' + c.id; }
      case 'seekClip': { const c = any(); Editor.seek(c.start + c.duration * rand(2)); return 'seek into ' + c.id; }
      case 'seek': Editor.seek(rand(3) * p.duration); return 'seek';
      case 'roll': {
        const lefts = clips.filter(nextTo); if (!lefts.length) return 'roll: none';
        const a = lefts[Math.floor(rand(4) * lefts.length)], b = nextTo(a);
        Editor.rollEdit(a.id, b.id, a.start + a.duration + (Math.round(rand(5) * 10) - 5) / fps); return 'roll ' + a.id + '|' + b.id;
      }
      case 'splitEdit': {
        const linked = clips.filter(c => c.linkGroup); if (!linked.length) return 'split edit: none';
        const c = linked[Math.floor(rand(6) * linked.length)], edge = rand(7) < .5 ? 'start' : 'end';
        const at = (edge === 'start' ? c.start : c.start + c.duration) + (Math.round(rand(8) * 16) - 8) / fps;
        Editor.withoutLinks(() => Editor.trimEdge(c.id, edge, at)); return 'J/L ' + c.id + ' ' + edge;
      }
      case 'trim': { const edge = rand(9) < .5 ? 'start' : 'end';
        Editor.trimEdge(sel.id, edge, (edge === 'start' ? sel.start : sel.start + sel.duration) + (Math.round(rand(10) * 20) - 10) / fps, {ripple: rand(11) < .5});
        return 'trim ' + sel.id; }
      case 'shorten': { // A length-only change to a drawn clip: it keeps its start.
        const drawn = new Set([...document.querySelectorAll('.timeline-clip[data-clip]')].map(node => node.dataset.clip));
        const candidates = clips.filter(c => drawn.has(c.id)), c = candidates[Math.floor(rand(37) * candidates.length)];
        const frames = 1 + Math.floor(rand(38) * 4); if (!c || c.duration <= (frames + 1) / fps) return 'shorten: none';
        Editor.trimEdge(c.id, 'end', c.start + c.duration - frames / fps); return 'shorten ' + c.id; }
      case 'grade': { const pictures = clips.filter(c => c.type === 'video'), c = pictures[Math.floor(rand(12) * pictures.length)];
        Editor.updateClip(c.id, {color: {...c.color, brightness: 60 + Math.round(rand(13) * 80)}}); return 'grade ' + c.id; }
      case 'label': { const c = any(14); Editor.updateClip(c.id, {colorLabel: rand(15) < .5 ? 'blue' : 'green'}); return 'label ' + c.id; }
      case 'mediaLabel': Editor.editProject(n => { const m = n.media[Math.floor(rand(16) * n.media.length)];
        m.colorLabel = rand(17) < .5 ? 'yellow' : 'violet'; if (rand(18) < .3) m.name = 'Renamed ' + Math.round(rand(19) * 99); }); return 'media label';
      case 'ramp': {
        const loose = clips.filter(c => c.type === 'video' && !c.linkGroup && !isMulticam(c)); if (!loose.length) return 'ramp: none';
        const c = loose[Math.floor(rand(20) * loose.length)];
        Editor.editProject(n => { const t = n.clips.find(x => x.id === c.id);
          const ramp = SpliceEffects.presetRamp(['smoothSlowMo', 'speedUp', 'fastToSlow'][Math.floor(rand(21) * 3)], t.duration * (Number(t.speed) || 1));
          t.keyframes = {...(t.keyframes || {}), speed: ramp.keys}; t.duration = Math.max(1 / fps, Math.round(ramp.duration * fps) / fps); });
        return 'ramp ' + c.id;
      }
      case 'unramp': { const c = clips.find(c => c.keyframes?.speed?.length); if (!c) return 'unramp: none';
        Editor.editProject(n => { const t = n.clips.find(x => x.id === c.id); const {speed, ...rest} = t.keyframes; t.keyframes = rest; t.speed = 1; });
        return 'unramp ' + c.id; }
      case 'opacityKeys': Editor.updateClip(sel.id, {keyframes: {...(sel.keyframes || {}),
        opacity: [{time: 0, value: 100}, {time: Math.max(.04, sel.duration / 2), value: Math.round(rand(22) * 100)}]}}); return 'opacity keys ' + sel.id;
      case 'enable': { const c = any(23); Editor.toggleEnabled([c.id]); return 'enable ' + c.id; }
      case 'lock': { const [track, type] = [[1, 'video'], [2, 'video'], [-1, 'audio'], [-2, 'audio'], [3, 'title']][Math.floor(rand(24) * 5)];
        Editor.setTrackState(track, type, {locked: !Editor.isTrackLocked(track, type)}); return 'lock ' + type + ' ' + track; }
      case 'hide': { const [track, type] = [[1, 'video'], [2, 'video'], [3, 'title']][Math.floor(rand(25) * 3)];
        Editor.setTrackState(track, type, {hidden: !Editor.isTrackHidden(track, type)}); return 'hide ' + type + ' ' + track; }
      case 'syncLock': { const [track, type] = [[1, 'video'], [2, 'video'], [-1, 'audio'], [-2, 'audio']][Math.floor(rand(26) * 4)];
        Editor.setTrackState(track, type, {syncLocked: !Editor.isTrackSyncLocked(track, type)}); return 'sync lock ' + type + ' ' + track; }
      case 'nest': { const v2 = clips.filter(c => c.type === 'video' && c.track === 2 && !c.linkGroup).sort((a, b) => a.start - b.start);
        if (v2.length < 2) return 'nest: none'; const i = Math.floor(rand(27) * (v2.length - 1));
        SpliceNested.nestSelection([v2[i].id, v2[i + 1].id], {name: 'N' + Math.round(rand(28) * 999)}); return 'nest ' + v2[i].id; }
      case 'unnest': { const c = clips.find(isNest); if (!c) return 'unnest: none'; SpliceNested.unnestClip(c.id); return 'unnest ' + c.id; }
      case 'angle': { const c = clips.find(c => isMulticam(c) && c.type === 'video'); if (!c) return 'angle: none';
        Editor.seek(c.start + c.duration * (.2 + .6 * rand(29))); Editor.select(c.id); SpliceMulticam.switchAngle(rand(30) < .5 ? 0 : 1, {cut: rand(31) < .5});
        return 'angle ' + c.id; }
      case 'speed': if (sel.keyframes?.speed) return 'speed: ramped'; Editor.setClipSpeed(sel.id, [50, 100, 200][Math.floor(rand(32) * 3)]); return 'speed ' + sel.id;
      case 'transition': Editor.select(any(33).id); Editor.addTransition(); return 'transition';
      case 'gesture': {
        // An Inspector-style drag: several edits inside one gesture, through updateClip and editProject.
        Editor.beginGesture();
        try {
          Editor.updateClip(sel.id, {colorLabel: 'orange'});
          Editor.editProject(n => { const t = n.clips.find(x => x.id === sel.id); if (t) t.colorLabel = rand(34) < .5 ? 'purple' : 'cyan'; });
          if (rand(35) < .5) Editor.toggleEnabled([sel.id]);
          if (rand(36) < .5) Editor.updateClip(sel.id, {duration: Math.max(1 / fps, Math.round((sel.duration - 3 / fps) * fps) / fps)});
        } finally { Editor.endGesture(); }
        return 'gesture ' + sel.id;
      }
    }
    throw Error('unknown edit ' + kind);
  }, {kind, r: Array.from({length: 40}, () => rnd())});
}

// Clicks and drags on clip nodes in view.
async function pointerEdit(page, kind) {
  const nodes = await page.evaluate(() => [...document.querySelectorAll('.timeline-clip[data-clip]')].map(node => {
    const box = node.getBoundingClientRect(); return {id: node.dataset.clip, x: box.left, y: box.top, w: box.width, h: box.height};
  }).filter(n => n.w > 30 && n.x > 220 && n.x + n.w < 1400 && n.y > 300 && n.y < 880));
  if (kind === 'scroll') {
    await page.evaluate(f => { const s = document.getElementById('track-scroll'); s.scrollLeft = f * (s.scrollWidth - s.clientWidth); }, rnd());
    return 'scroll';
  }
  if (!nodes.length) return kind + ': nothing in view';
  const n = pick(nodes), y = n.y + n.h / 2;
  if (kind === 'ctrlClick') { await page.keyboard.down('Control'); await page.mouse.click(n.x + n.w / 2, y); await page.keyboard.up('Control'); }
  else if (kind === 'clickEdge') await page.mouse.click(rnd() < .5 ? n.x + 2 : n.x + n.w - 2, y);
  else {
    await page.mouse.move(n.x + n.w / 2, y); await page.mouse.down();
    for (let i = 1; i <= 5; i++) await page.mouse.move(n.x + n.w / 2 + i * 12 * (rnd() < .5 ? 1 : -1), y);
    await page.mouse.up();
  }
  return kind + ' ' + n.id;
}

(async () => {
  const started = Date.now();
  const splice = await startSplice('splice-fuzz-');
  try {
    const {page, errors} = await openPage(splice);
    const clipCount = await build(page);
    await page.keyboard.press('Equal'); await page.keyboard.press('Equal');
    await settle(page);
    const weights = [['key', 30], ['select', 8], ['seekClip', 8], ['seek', 3], ['roll', 4], ['splitEdit', 4], ['trim', 4], ['shorten', 4], ['grade', 4], ['label', 3],
      ['mediaLabel', 2], ['ramp', 3], ['unramp', 2], ['opacityKeys', 2], ['enable', 3], ['lock', 3], ['hide', 2], ['syncLock', 2], ['nest', 2],
      ['unnest', 2], ['angle', 3], ['speed', 2], ['transition', 2], ['gesture', 4], ['ctrlClick', 4], ['clickEdge', 4], ['drag', 2], ['scroll', 4]];
    const total = weights.reduce((sum, [, weight]) => sum + weight, 0);
    const choose = () => { let x = rnd() * total; for (const [kind, weight] of weights) { x -= weight; if (x < 0) return kind; } return 'key'; };
    const failures = [];
    let refused = 0;
    for (let op = 0; op < OPS; op++) {
      const kind = choose();
      let label;
      try {
        if (kind === 'key') { const key = pick(keys); await page.evaluate(() => document.activeElement?.blur?.()); await page.keyboard.press(key); label = 'key ' + key; }
        else if (['ctrlClick', 'clickEdge', 'drag', 'scroll'].includes(kind)) label = await pointerEdit(page, kind);
        else label = await apiEdit(page, kind);
      } catch (error) {
        // A refused edit (a locked track, no room) is part of the run: it must change nothing.
        refused++; label = kind + ' refused: ' + String(error.message).split('\n')[0].slice(0, 100);
      }
      await page.evaluate(() => { for (const d of document.querySelectorAll('dialog[open]')) d.close(); document.querySelectorAll('.popup-menu, .sync-menu').forEach(m => m.remove()); });
      await settle(page);
      const kept = await serialise(page);
      await page.evaluate(() => { window.dispatchEvent(new Event('pointercancel')); window.dispatchEvent(new Event('resize')); });
      await frames(page);
      const problems = differences(kept, await serialise(page));
      if (process.env.SPLICE_FUZZ_LOG) console.log(op, label, problems.length ? 'MISMATCH' : 'ok');
      if (problems.length) failures.push(`op ${op} (${label}):\n  ` + problems.slice(0, 4).join('\n  '));
    }
    assert.deepEqual(errors, [], 'page errors');
    assert.equal(failures.length, 0, `${failures.length} of ${OPS} edits left the timeline unlike a fresh drawing (seed ${SEED}):\n` + failures.slice(0, 5).join('\n'));
    const final = await page.evaluate(() => Editor.get().project.clips.length);
    console.log(`Timeline fuzz seed ${SEED}: ${OPS} edits (${refused} refused) on ${clipCount} clips, now ${final}; every redraw matched a fresh drawing, in time order, in ${Math.round((Date.now() - started) / 1000)} s.`);
  } finally {
    await splice.stop();
  }
})().catch(error => { console.error(error); process.exitCode = 1; });
