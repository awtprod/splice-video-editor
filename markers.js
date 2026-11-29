// Markers: sequence markers (project.markers, at sequence times) and clip markers (clip.markers,
// at times in the clip's source, so they stay on their frame when the clip is trimmed or moved).
// Each has a name, and optionally a colour (Editor.MARKER_COLORS), a note and a duration (a range
// marker). M adds a sequence marker at the playhead and Alt+M a clip marker on the selected clip,
// both without asking anything; the Markers panel (a tab beside Media) lists them all, with
// jump-to, inline editing, delete and a colour filter. No prompt anywhere.
window.SpliceMarkers = (() => {
  const editor = window.Editor;
  const COLORS = editor.MARKER_COLORS;
  const HEX = {green: '#3fb950', red: '#e5534b', purple: '#a371f7', orange: '#f0883e', yellow: '#e3b341', white: '#e6edf3', blue: '#539bf5', cyan: '#39c5cf'};
  const colorOf = marker => COLORS.includes(marker?.color) ? marker.color : COLORS[0];
  const hex = marker => HEX[colorOf(marker)];
  const esc = value => String(value ?? '').replace(/[&<>"']/g, c => ({'&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'}[c]));
  let filter = {color: '', scope: 'all'}, focusNext = null;

  const frameTime = state => Math.round(state.time * state.project.fps) / state.project.fps;
  // "Marker N", N one more than the highest such number in `markers`.
  function nextName(markers) {
    let highest = 0;
    for (const marker of markers) { const match = /^Marker (\d+)$/.exec(marker.name || ''); if (match) highest = Math.max(highest, Number(match[1])); }
    return 'Marker ' + (highest + 1);
  }
  const allNames = project => [...(project.markers || []), ...project.clips.flatMap(clip => clip.markers || [])];

  // The clip markers a clip shows: those inside the source range it plays, with where they sit.
  function clipMarkersShown(clip) {
    if (!clip.markers?.length) return [];
    const out = [];
    for (const marker of clip.markers) {
      const local = window.SpliceMatchFrame.localFor(clip, marker.time);
      if (local === null) continue;
      const tail = marker.duration ? window.SpliceMatchFrame.localFor(clip, Math.min(marker.time + marker.duration, clip.in + window.SpliceEffects.sourceDelta(clip, 0, clip.duration) - 1e-6)) : null;
      out.push({marker, local, length: tail === null ? 0 : Math.abs(tail - local)});
    }
    return out;
  }
  // Every marker as a panel row: sequence markers, then clip markers in timeline order.
  function rows(project) {
    const list = (project.markers || []).map(marker => ({marker, kind: 'sequence', time: marker.time}));
    for (const clip of project.clips)
      for (const {marker, local} of clipMarkersShown(clip)) list.push({marker, kind: 'clip', clip, time: clip.start + local});
    return list.sort((a, b) => a.time - b.time || (a.kind === 'clip') - (b.kind === 'clip'));
  }

  // Add a sequence marker at the playhead; on a frame that has one, open it in the panel instead.
  function addSequence() {
    const state = editor.get(), at = frameTime(state), fps = state.project.fps;
    const here = (state.project.markers || []).find(m => Math.round(m.time * fps) === Math.round(at * fps));
    if (here) return reveal(here.id);
    const marker = {id: crypto.randomUUID(), name: nextName(allNames(state.project)), time: at, color: COLORS[0]};
    editor.editProject(p => { p.markers = [...(p.markers || []), marker]; });
    return marker;
  }
  // Add a clip marker on the selected clip (else the clip under the playhead) at the playhead.
  function addClip(clip = null) {
    const state = editor.get();
    clip ||= state.selected && state.selected.start <= state.time + 1e-6 && state.time < state.selected.start + state.selected.duration - 1e-6 ? state.selected : state.activeClip || state.activeAudio;
    if (!clip || clip.type === 'title') throw new Error('Select a clip under the playhead to add a clip marker.');
    const local = Math.min(Math.max(0, frameTime(state) - clip.start), clip.duration - 1 / state.project.fps);
    const source = window.SpliceMatchFrame.sourceAt(clip, local);
    const fps = state.project.fps;
    const here = (clip.markers || []).find(m => Math.abs(m.time - source) < .5 / fps);
    if (here) return reveal(here.id);
    const marker = {id: crypto.randomUUID(), name: nextName(allNames(state.project)), time: Math.round(source * 1e6) / 1e6, color: 'blue'};
    editor.editProject(p => {
      const index = p.clips.findIndex(c => c.id === clip.id);
      p.clips[index] = {...p.clips[index], markers: [...(p.clips[index].markers || []), marker]};
    });
    return marker;
  }
  // Change or remove (patch null) the marker with this id, wherever it is. One undo step.
  function update(id, patch) {
    editor.editProject(p => {
      const change = list => {
        const index = list.findIndex(m => m.id === id);
        if (index < 0) return null;
        const next = [...list];
        if (patch === null) next.splice(index, 1);
        else {
          const marker = {...list[index], ...patch};
          for (const key of Object.keys(patch)) if (patch[key] === undefined || patch[key] === '' && key === 'note') delete marker[key];
          next[index] = marker;
        }
        return next;
      };
      const sequence = p.markers && change(p.markers);
      if (sequence) { p.markers = sequence; return; }
      for (let index = 0; index < p.clips.length; index++) {
        const clipList = p.clips[index].markers && change(p.clips[index].markers);
        if (clipList) {
          const clip = {...p.clips[index], markers: clipList};
          if (!clipList.length) delete clip.markers;
          p.clips[index] = clip;
          return;
        }
      }
    });
  }
  function find(project, id) {
    const sequence = (project.markers || []).find(m => m.id === id);
    if (sequence) return {marker: sequence, kind: 'sequence', time: sequence.time};
    for (const clip of project.clips) {
      const marker = (clip.markers || []).find(m => m.id === id);
      if (marker) { const local = window.SpliceMatchFrame.localFor(clip, marker.time); return {marker, kind: 'clip', clip, time: local === null ? clip.start : clip.start + local}; }
    }
    return null;
  }
  function jump(id) {
    const found = find(editor.get().project, id);
    if (!found) return;
    editor.seek(found.time);
    if (found.clip) editor.select(found.clip.id);
  }
  // Open the Markers panel on this marker, its name ready to type.
  function reveal(id) {
    focusNext = {id, field: 'name'};
    window.SpliceWorkspace?.showLibrary?.('markers');
    return null;
  }
  // [ and ]: sequence markers, the ends of range markers, and the selected clip's markers.
  function times(state) {
    const list = [];
    for (const marker of state.project.markers || []) { list.push(marker.time); if (marker.duration) list.push(marker.time + marker.duration); }
    if (state.selected) for (const {local} of clipMarkersShown(state.selected)) list.push(state.selected.start + local);
    return list;
  }

  // The Markers panel (renderLibrary's "markers" tab). Re-rendered after each edit; a field being
  // typed in keeps its focus and caret.
  function render(body, state, notify) {
    const active = document.activeElement, keep = active && body.contains(active) && active.dataset.field ?
      {id: active.closest('[data-marker]')?.dataset.marker, field: active.dataset.field, start: active.selectionStart, end: active.selectionEnd} : null;
    const all = rows(state.project);
    const shown = all.filter(row => (!filter.color || colorOf(row.marker) === filter.color) && (filter.scope === 'all' || filter.scope === row.kind));
    const fps = state.project.fps;
    const durationText = marker => marker.duration ? editor.formatTimecode(marker.duration, fps, false) : '';
    body.innerHTML = '<div class="marker-panel">' +
      '<div class="marker-tools"><button type="button" data-marker-add="sequence" title="Add a sequence marker at the playhead (M)">+ Marker</button>' +
      '<button type="button" data-marker-add="clip" title="Add a clip marker on the selected clip at the playhead (Alt+M)">+ Clip marker</button>' +
      `<select class="marker-scope" aria-label="Show markers" title="Show all markers, sequence markers or clip markers"><option value="all">All</option><option value="sequence">Sequence</option><option value="clip">Clip</option></select></div>` +
      '<div class="marker-colors" role="group" aria-label="Filter by colour"><button type="button" data-filter-color="" aria-pressed="' + !filter.color + '" title="Markers of any colour">Any</button>' +
      COLORS.map(color => `<button type="button" class="marker-chip" data-filter-color="${color}" aria-pressed="${filter.color === color}" title="Only ${color} markers" aria-label="Only ${color} markers" style="--marker-color:${HEX[color]}"></button>`).join('') +
      // The count shares the colour row: in a short window every line above the list is one less row of markers.
      `<span class="marker-count" title="${shown.length} of ${all.length} marker${all.length === 1 ? '' : 's'} shown">${shown.length} of ${all.length}</span></div>` +
      (shown.length ? '<ol class="marker-list">' + shown.map(({marker, kind, clip, time}) =>
        `<li class="marker-row" data-marker="${esc(marker.id)}" style="--marker-color:${hex(marker)}">` +
        `<select class="marker-color" data-field="color" aria-label="Colour of ${esc(marker.name)}">${COLORS.map(color => `<option value="${color}"${color === colorOf(marker) ? ' selected' : ''}>${color[0].toUpperCase() + color.slice(1)}</option>`).join('')}</select>` +
        `<input class="marker-name" data-field="name" value="${esc(marker.name)}" aria-label="Marker name" maxlength="500">` +
        `<button type="button" class="marker-time" data-jump title="Go to this marker">${esc(editor.sequenceTimecode(time))}</button>` +
        `<span class="marker-kind">${kind === 'clip' ? 'Clip · ' + esc(clip.title || state.project.media.find(m => m.id === clip.mediaId)?.name || '') : 'Sequence'}</span>` +
        `<label class="marker-duration">Duration <input data-field="duration" value="${esc(durationText(marker))}" placeholder="point" aria-label="Duration of ${esc(marker.name)} (frames or timecode)" title="Frames (12) or timecode (00:00:01:05); empty for a point marker"></label>` +
        `<button type="button" class="marker-delete" data-delete title="Delete this marker" aria-label="Delete ${esc(marker.name)}">×</button>` +
        `<textarea class="marker-note" data-field="note" rows="1" placeholder="Note" aria-label="Note for ${esc(marker.name)}" maxlength="4000">${esc(marker.note || '')}</textarea></li>`).join('') + '</ol>' :
        `<p class="marker-empty">${all.length ? 'No markers match this filter.' : 'No markers yet. Press M to mark the playhead, or Alt+M to mark the selected clip.'}</p>`) +
      '</div>';
    body.querySelector('.marker-scope').value = filter.scope;
    body.querySelector('.marker-scope').onchange = event => { filter.scope = event.target.value; render(body, editor.get(), notify); };
    for (const button of body.querySelectorAll('[data-filter-color]'))
      button.onclick = () => { filter.color = button.dataset.filterColor; render(body, editor.get(), notify); };
    for (const button of body.querySelectorAll('[data-marker-add]'))
      button.onclick = () => {
        try {
          const added = button.dataset.markerAdd === 'clip' ? addClip() : addSequence();
          if (added) reveal(added.id);
        } catch (error) { notify(error.message); }
      };
    for (const row of body.querySelectorAll('[data-marker]')) {
      const id = row.dataset.marker;
      row.querySelector('[data-jump]').onclick = () => jump(id);
      row.querySelector('[data-delete]').onclick = () => { try { update(id, null); } catch (error) { notify(error.message); } };
      for (const field of row.querySelectorAll('[data-field]')) {
        const commit = () => {
          const value = field.value, marker = find(editor.get().project, id)?.marker;
          if (!marker) return;
          try {
            if (field.dataset.field === 'name') {
              const name = value.trim();
              if (!name) { field.value = marker.name; return notify('A marker needs a name. Use × to delete it.'); }
              if (name !== marker.name) update(id, {name});
            } else if (field.dataset.field === 'note') {
              if (value !== (marker.note || '')) update(id, {note: value});
            } else if (field.dataset.field === 'color') {
              if (value !== colorOf(marker)) update(id, {color: value});
            } else if (field.dataset.field === 'duration') {
              const seconds = value.trim() ? editor.parseDuration(value) : 0;
              if (Math.abs(seconds - (marker.duration || 0)) > 1e-9) update(id, {duration: seconds || undefined});
              else field.value = durationText(marker);
            }
          } catch (error) { field.value = field.dataset.field === 'duration' ? durationText(marker) : field.value; notify(error.message); }
        };
        field.addEventListener('change', commit);
        field.addEventListener('keydown', event => {
          if (event.key === 'Enter' && !(field.tagName === 'TEXTAREA' && event.shiftKey)) { event.preventDefault(); field.blur(); }
          if (event.key === 'Escape') { event.preventDefault(); event.stopPropagation(); const marker = find(editor.get().project, id)?.marker; if (marker) field.value = field.dataset.field === 'duration' ? durationText(marker) : field.dataset.field === 'note' ? marker.note || '' : field.dataset.field === 'name' ? marker.name : field.value; field.blur(); }
        });
      }
    }
    const target = focusNext || keep;
    focusNext = null;
    if (target?.id) {
      const field = body.querySelector(`[data-marker="${CSS.escape(target.id)}"] [data-field="${target.field}"]`);
      if (field) {
        field.focus();
        if (keep && target === keep && Number.isInteger(keep.start)) { try { field.setSelectionRange(keep.start, keep.end); } catch {} }
        else field.select?.();
        field.scrollIntoView({block: 'nearest'});
      }
    }
  }

  return {COLORS, HEX, hex, colorOf, addSequence, addClip, update, find, jump, reveal, render, rows, times, clipMarkersShown,
    filter: () => ({...filter}), setFilter: next => { filter = {...filter, ...next}; }};
})();
