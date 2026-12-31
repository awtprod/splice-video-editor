// File inputs grant access to bytes, but their blob URLs expire with the page.
// Keep explicitly imported files on this workstation so saved cuts can reopen.
window.SpliceMedia = (() => {
  let database;
  const urls = new Map();
  const basename = (path) =>
    String(path || "")
      .split(/[\\/]/)
      .pop()
      .toLowerCase();
  const bundled = (src) =>
    /^(?:\.\/|\/)?assets\/(?:ridge|forest|valley|lake)\.(?:mp4|jpg)$|^(?:\.\/|\/)?assets\/score\.wav$/.test(
      src,
    );
  // Managed copies and proxies, or originals linked in place (desktop and
  // python3 server.py on this machine): the server resolves those through
  // its registry of paths the user picked.
  const localMedia = (src) => /^\/media\/(?:linked\/)?[a-f0-9]{32}\/[^/]+$/.test(src);
  const key = (item) =>
    /^m\d+$/.test(item.id) && item.path ? "path:" + item.path : item.id;
  const open = () => {
    if (!database)
      database = new Promise((resolve, reject) => {
        const request = indexedDB.open("splice-media", 1);
        request.onupgradeneeded = () => {
          const store = request.result.createObjectStore("files", {
            keyPath: "id",
          });
          store.createIndex("path", "path");
        };
        request.onsuccess = () => resolve(request.result);
        request.onerror = () => {
          database = null;
          reject(request.error);
        };
      });
    return database;
  };
  const read = (request) =>
    new Promise((resolve, reject) => {
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => reject(request.error);
    });
  function matches(item, file) {
    return (
      (item.offline || !item.src) &&
      [item.path, item.name].some(
        (key) => basename(key) === basename(file.name),
      )
    );
  }
  function matchFolder(items, files) {
    const parts = path => String(path||'').toLowerCase().split(/[\\/]/).filter(Boolean);
    const ordered = [];
    const consumed = new Set();
    for(const item of items.filter(m=>m.offline)){
      const source=parts(item.path||item.name);
      const options=files.filter(f=>basename(f.name)===source.at(-1)).map(file=>{
        const candidate=parts(file.webkitRelativePath||file.name);
        let count=0;
        while(count<Math.min(source.length,candidate.length) && source.at(-1-count)===candidate.at(-1-count))count++;
        return {file,count,depth:candidate.length};
      }).sort((a,b)=>b.count-a.count);
      if(!options.length)continue;
      if(options[0].count===options[1]?.count || consumed.has(options[0].file))
        throw Error('Ambiguous copies of '+item.name+'. Relink this source individually.');
      const {file,count,depth}=options[0];
      // A chosen card folder can share its name and filenames with another camera.
      consumed.add(file);ordered.push({item,file,matched:count,needsConfirmation:count<3||count<depth});
    }
    return ordered;
  }
  async function putRecords(records) {
    const db = await open();
    const transaction = db.transaction("files", "readwrite");
    const committed = new Promise((resolve, reject) => {
      transaction.oncomplete = resolve;
      transaction.onabort = () =>
        reject(
          transaction.error || new Error("Could not store this media file."),
        );
    });
    const store=transaction.objectStore("files");
    for(const record of records)store.put(record);
    await committed;
  }
  async function upload(file) {
    const response = await fetch('/api/media/upload?name='+encodeURIComponent(file.name), {
      method:'POST',body:file,signal:AbortSignal.timeout(60 * 60 * 1000)
    });
    const result = await response.json().catch(() => ({}));
    if (!response.ok || !localMedia(result.src)) throw Error(result.error || 'Import failed.');
    return result.src;
  }
  // A picked original stays where it is. Picker entries look like Files to
  // the editor (name, webkitRelativePath) and carry the absolute path.
  let noticeShown = false;
  async function exists(src) {
    if (!localMedia(src) && !bundled(src)) return false;
    return (await fetch(src,{method:'HEAD',cache:'no-store',signal:AbortSignal.timeout(15000)})).ok;
  }
  async function probe(src) {
    const response=await fetch('/api/media/info?src='+encodeURIComponent(src),{signal:AbortSignal.timeout(30000)});
    const data=await response.json().catch(()=>({}));
    if(!response.ok) throw Error(data.error||'Could not inspect the original source');
    return data;
  }
  async function makeProxy(src, seekOptimized=false, audioStream=null, gradingData=false, rawSettings=null) {
    const response=await fetch('/api/media/proxy',{method:'POST',headers:{'Content-Type':'application/json'},
      body:JSON.stringify({src,seekOptimized,audioStream,gradingData,rawSettings}),signal:AbortSignal.timeout(3650000)});
    const data=await response.json().catch(()=>({}));
    if(!response.ok || !localMedia(data.src)) throw Error(data.error||'Could not create edit proxy');
    return data.src;
  }
  async function makeRawProxy(src, rawSettings=null, seekOptimized=false, audioStream=null) {
    const response=await fetch('/api/raw/preview',{method:'POST',headers:{'Content-Type':'application/json'},
      body:JSON.stringify({src,rawSettings,seekOptimized,audioStream}),signal:AbortSignal.timeout(3650000)});
    const data=await response.json().catch(()=>({}));
    if(!response.ok || !localMedia(data.src)) throw Error(data.error||'Could not decode Camera RAW preview');
    return data.src;
  }
  const previewJobs = new Map();
  const previewKey = (item,stream,grading) => JSON.stringify([item.originalSrc||item.src,!!item.seekOptimized,stream,grading]);
  const rawPreviewKey = (item,rawSettings,stream) => JSON.stringify(['raw',item.originalSrc||item.src,!!item.seekOptimized,stream??null,rawSettings||null]);
  function hdrPreviewStatus(item, stream=item?.audioStream??null) {
    return item?.src ? previewJobs.get(previewKey(item,stream,true)) : undefined;
  }
  function rawPreviewStatus(item, rawSettings, stream=item?.audioStream??null) {
    return item?.src ? previewJobs.get(rawPreviewKey(item,rawSettings,stream)) : undefined;
  }
  // A clip's own RAW settings: a proxy decoded with them by the background queue (proxy_jobs.py,
  // through ingest.js), with progress, cancel and retry like every proxy. Until it is ready the
  // clip shows its source's default proxy. `replaces`: the settings the clip had before, whose
  // proxy is cancelled when no other clip still uses them (raw-inspector.js decides). A stale job
  // whose id has not come back yet (settings changed again before the queue answered) is marked
  // superseded and cancelled as soon as its id arrives, unless something asks for it again first.
  function prepareRawPreview(item, rawSettings, stream=item?.audioStream??null, retry=false, replaces=undefined) {
    if (!item?.src || item.offline || !item.raw) return;
    const key=rawPreviewKey(item,rawSettings,stream), source=item.originalSrc||item.src;
    let job=previewJobs.get(key);
    if (job && !(retry && job.error)) { delete job.superseded; return job; }
    const stale=replaces===undefined ? null : previewJobs.get(rawPreviewKey(item,replaces,stream));
    job={pending:true,progress:0};
    previewJobs.set(key,job);
    if (previewJobs.size>500) {
      const expired=[...previewJobs].find(([,entry])=>!entry.pending);
      if (expired) previewJobs.delete(expired[0]);
    }
    const queue=window.SpliceIngest?.queueRaw;
    if (!queue) {  // no queue (a page without ingest.js): decode in the request, as before
      job.done=makeRawProxy(source,rawSettings,item.seekOptimized===true,stream).then(src=>{job.src=src;})
        .catch(error=>{job.error=error.message;}).finally(()=>{job.pending=false;window.Editor?.refreshMedia?.();});
      return job;
    }
    const entry={src:source,rawSettings:rawSettings||null,audioStream:stream??null};
    if (stale?.id && stale!==job) entry.replaces=[stale.id];
    else if (stale && stale!==job && stale.pending) stale.superseded=true;
    job.done=queue(entry,update=>{
      if (previewJobs.get(key)!==job) return;
      job.id=update.id;
      if (job.superseded && ['queued','running'].includes(update.state)) {
        delete job.superseded;
        window.SpliceIngest?.supersede?.([job.id]).catch(()=>{});
      }
      job.progress=update.progress||0;
      if (update.state==='ready') { job.src=update.result; job.pending=false; delete job.error; }
      else if (update.state==='failed') { job.pending=false; job.error=update.error||'Could not decode Camera RAW preview'; }
      else if (update.state==='cancelled') { previewJobs.delete(key); }  // superseded: a later draw asks again
      else { job.pending=true; delete job.error; }  // queued, running, or retried from the Proxies window
      window.dispatchEvent(new CustomEvent('splice-raw-preview'));
      if (update.state!=='running' || job.src) window.Editor?.refreshMedia?.();
    }).catch(error=>{
      if (previewJobs.get(key)!==job) return;
      job.pending=false; job.error=error.message;
      window.dispatchEvent(new CustomEvent('splice-raw-preview'));
      window.Editor?.refreshMedia?.();
    });
    return job;
  }
  function preparePreview(item, stream, grading=false, retry=false) {
    if (!item.src || item.offline) return;
    const key=previewKey(item,stream,grading);
    let job=previewJobs.get(key);
    if (job && !(retry && job.error)) return job;
    job={pending:true};
    previewJobs.set(key,job);
    if (previewJobs.size>500) {
      const expired=[...previewJobs].find(([,entry])=>!entry.pending);
      if (expired) previewJobs.delete(expired[0]);
    }
    job.done=makeProxy(item.originalSrc||item.src,item.seekOptimized===true,stream,grading).then(src=>{
      job.src=src;
    }).catch(error=>{
      job.error=error.message;
    }).finally(()=>{
      job.pending=false;
      window.Editor?.refreshMedia?.();
    });
    return job;
  }
  // Metadata only: a linked original is usable at once. When it needs an edit proxy (camera RAW
  // always does), the item keeps the original as its source with proxyPending set; the background
  // ingest queue builds the proxy (ingest.js) and swaps it in. Linking never decodes RAW.
  function mediaItem(info, originalSrc, file, linked) {
    const base={...info,src:originalSrc,originalSrc,name:file.name,path:linked?linked.sourcePath:file.name,linked:!!linked,
                sourceFingerprint:linked?.fingerprint,offline:false,seekOptimized:false,audioStream:null};
    if (info.proxyRecommended) base.proxyPending=true;
    return window.SpliceIngest?.prepare?.(base) ?? base;
  }
  // Every picked original in one request (linked and probed in parallel on the server); files
  // handed over as bytes are uploaded one at a time. Resolves in the order given, or throws the
  // first file's error.
  async function importMany(files, signal) {
    files=Array.from(files);
    const pick=files.filter(file=>typeof file.splicePath==='string' && !file.spliceLinked?.info);
    const linked=new Map();
    for (let start=0; start<pick.length; start+=500) {
      const batch=pick.slice(start,start+500);
      const response=await fetch('/api/media/link',{method:'POST',headers:{'Content-Type':'application/json'},
        body:JSON.stringify({paths:batch.map(file=>file.splicePath),describe:true}),
        signal:signal?AbortSignal.any([signal,AbortSignal.timeout(600000)]):AbortSignal.timeout(600000)});
      const result=await response.json().catch(()=>({}));
      if (result.notice && !noticeShown) { noticeShown = true; window.alert(result.notice); }
      if (!response.ok) throw Error(result.error || 'Could not link the selected files.');
      batch.forEach((file,index)=>linked.set(file,result.files?.[index]));
    }
    const out=[];
    for (const file of files) {
      let entry=file.spliceLinked?.info ? file.spliceLinked : linked.get(file);
      if (typeof file.splicePath==='string') {
        if (!entry && file.spliceLinked) entry={...file.spliceLinked, info: await probe(file.spliceLinked.src)};
        if (!entry || entry.error || !localMedia(entry.src) || !entry.info) throw Error(entry?.error || 'Could not link '+file.name+'.');
        out.push(mediaItem(entry.info,entry.src,file,entry));
      } else {
        const originalSrc=await upload(file);
        out.push(mediaItem(await probe(originalSrc),originalSrc,file,null));
      }
    }
    return out;
  }
  async function importFile(file) {
    return (await importMany([file]))[0];
  }
  const isNestedItem = (item) =>
    Boolean(item?.nestedProject) || Number.isInteger(item?.nestedSequence) ||
    (typeof item?.nestedSequence === 'string' && item.nestedSequence.length > 0);
  // A nested sequence's preview is rendered on the server and then filled in on its media item.
  // The item is never written to: it is part of the project, shared with undo states and trusted
  // by the editor's checks, so Editor.replaceMedia puts an updated copy in its place.
  // Requests and finished previews are kept per nested project object, the sequence contents
  // the preview shows: an undo state's copy of the item picks up a finished preview here.
  const nestedRequests=new WeakMap(), nestedResults=new WeakMap();
  const replaceItem=(item,patch)=>window.Editor?.replaceMedia ? window.Editor.replaceMedia(item,patch) : item;
  // Forget the preview of `item`'s sequence; returns the item now in its place.
  function invalidateNested(item) {
    if (!item) return item;
    if (item.nestedProject) { nestedRequests.delete(item.nestedProject); nestedResults.delete(item.nestedProject); }
    return replaceItem(item,{src:'',proxyState:undefined,proxyError:undefined});
  }
  function prepareNested(item,retry=false) {
    if(!item?.nestedProject) return;
    if(retry) item=invalidateNested(item);
    if(item.src) return;
    const contents=item.nestedProject;
    if(nestedRequests.has(contents) && !retry) {
      const result=nestedResults.get(contents);
      if(result && replaceItem(item,result)!==item) queueMicrotask(()=>window.Editor?.refreshMedia?.());
      return nestedRequests.get(contents);
    }
    const preparing=replaceItem(item,{proxyState:'preparing',proxyError:undefined});
    const task=(async()=>{
      let result;
      try {
        const project=await forPremiere(contents);
        const minimumDuration = typeof preparing.nestedSequence === 'string' ? preparing.duration : 0;
        const response=await fetch('/api/media/nested-preview',{method:'POST',headers:{'Content-Type':'application/json'},
                                 body:JSON.stringify({project,minimumDuration}),signal:AbortSignal.timeout(3600000)});
        const body=await response.json().catch(()=>({}));
        if(!response.ok||!localMedia(body.src))throw Error(body.error||'Nested preview failed');
        result={src:body.src,colorSpace:'bt709',proxyState:'ready',offline:false};
      }catch(e){result={proxyState:'unavailable',proxyError:e.message};}
      // A retry (or an edit to the sequence) since this request started has superseded it.
      if(nestedRequests.get(contents)!==task) return;
      nestedResults.set(contents,result);
      replaceItem(preparing,result);
      window.Editor?.refreshMedia?.();
    })();
    nestedRequests.set(contents,task);return task;
  }
  async function remember(item) {
    return rememberMany([item]);
  }
  function rememberMany(items) {
    return putRecords(items.map(item=>({id:key(item),path:item.path,serverSrc:item.originalSrc,previewSrc:item.src})));
  }
  async function restoreSource(item, original) {
    const metadata=await probe(original);
    // A missing edit proxy (camera RAW's included) is rebuilt by the background queue; seek
    // proxies are made here, as before.
    const now=item.seekOptimized;
    const src=now?await makeProxy(original,item.seekOptimized===true,item.audioStream??null):original;
    Object.assign(item,metadata,{src,originalSrc:original});
    if (!now && metadata.proxyRecommended) { item.proxyPending=true; window.SpliceIngest?.prepare?.(item); }
    else delete item.proxyPending;
  }
  function needsSourceProbe(item) {
    return !Number.isInteger(item.audioStreams) || !Array.isArray(item.audioStreamDetails) || (item.audioStreams>1 && !Array.isArray(item.audioStreamChannels)) ||
      (item.hdr && item.hdrPreviewVersion!==3) || (item.still && item.stillPreviewVersion!==1) || (item.raw && !item.rawFormat);
  }
  async function restore(project) {
    const db = await open();
    for (const item of project.media) {
      if (Number.isInteger(item.nativeGenerator) || item.nativeUnsupported) {
        item.offline=false;
        continue;
      }
      if (isNestedItem(item)) {
        if(item.nestedProject) await restore(item.nestedProject);
        if(item.src && (!localMedia(item.src)||!await exists(item.src)))item.src='';
        item.offline=false;
        continue;
      }
      if (item.multicam || item.parentMediaId) {
        continue;
      }
      if ((bundled(item.src) || localMedia(item.src)) && await exists(item.src)) {
        const original=item.originalSrc||item.src;
        const bundledStill=bundled(item.src) && /\.(png|jpe?g|bmp)$/i.test(item.src);
        if ((bundledStill || localMedia(item.src) && (!item.originalSrc || needsSourceProbe(item))) &&
            (original===item.src || await exists(original))) await restoreSource(item,original);
        item.offline = false;
        continue;
      }
      let record = await read(
        db.transaction("files").objectStore("files").get(key(item)),
      );
      if (!record && item.path) {
        const byPath = db
          .transaction("files")
          .objectStore("files")
          .index("path");
        if ((await read(byPath.count(item.path))) === 1) {
          record = await read(
            db
              .transaction("files")
              .objectStore("files")
              .index("path")
              .get(item.path),
          );
        }
      }
      if (record?.serverSrc && await exists(record.serverSrc)) {
        item.originalSrc=record.serverSrc;
        item.src=record.previewSrc && await exists(record.previewSrc) ? record.previewSrc : record.serverSrc;
        if(item.src===record.serverSrc || needsSourceProbe(item))
          await restoreSource(item,record.serverSrc);
        item.storageKey=record.id; item.offline=false;
      } else if (record?.file) {
        if (!urls.has(record.id))
          urls.set(record.id, URL.createObjectURL(record.file));
        item.src = urls.get(record.id);
        item.storageKey = record.id;
        item.offline = false;
      } else {
        item.src = "";
        item.offline = true;
      }
    }
    const byId = new Map(project.media.map(m => [m.id, m]));
    for (const item of project.media) {
      if (item.parentMediaId) {
        let cur = item, seen = new Set([item.id]);
        while (cur?.parentMediaId && !seen.has(cur.parentMediaId)) {
          seen.add(cur.parentMediaId);
          cur = byId.get(cur.parentMediaId);
        }
        if (cur && cur !== item) {
          item.src = cur.src || '';
          if (cur.originalSrc) item.originalSrc = cur.originalSrc;
          item.offline = !!cur.offline;
        } else {
          item.src = '';
          item.offline = true;
        }
      }
    }
    for (const item of project.media) {
      if (item.multicam) {
        const angles = Array.isArray(item.multicam.angles) ? item.multicam.angles : [];
        const first = angles.map(a => byId.get(a.mediaId)).find(Boolean);
        item.src = first?.src || '';
        item.offline = angles.length > 0 && angles.every(a => byId.get(a.mediaId)?.offline);
      }
    }
    return project;
  }
  async function forPremiere(project) {
    const copy = structuredClone(project);
    const db = await open();
    for (const item of copy.media) {
      delete item.thumb;
      if(isNestedItem(item)) {if(item.nestedProject) item.nestedProject=await forPremiere(item.nestedProject);continue;}
      if(item.multicam || item.parentMediaId) continue;
      if(localMedia(item.originalSrc) || bundled(item.originalSrc)) {item.src=item.originalSrc;continue;}
      if (!item.src || bundled(item.src) || localMedia(item.src)) continue;
      const record = await read(
        db
          .transaction("files")
          .objectStore("files")
          .get(item.storageKey || key(item)),
      );
      if (!record)
        throw new Error(
          "Relink " + item.name + " before saving a Premiere project.",
        );
      if (!record.serverSrc || !await exists(record.serverSrc)) {
        const response = await fetch(
          "/api/media/upload?name=" + encodeURIComponent(record.file.name),
          {
            method: "POST",
            body: record.file,
            signal: AbortSignal.timeout(300000),
          },
        );
        const result = await response.json().catch(() => ({}));
        if (!response.ok || !localMedia(result.src))
          throw new Error(result.error || "Could not store " + item.name);
        record.serverSrc = result.src;
        await putRecords([record]);
      }
      item.src = record.serverSrc;
    }
    const byId = new Map(copy.media.map(m => [m.id, m]));
    for (const item of copy.media) {
      if (item.parentMediaId) {
        let cur = item, seen = new Set([item.id]);
        while (cur?.parentMediaId && !seen.has(cur.parentMediaId)) {
          seen.add(cur.parentMediaId);
          cur = byId.get(cur.parentMediaId);
        }
        if (cur && cur !== item && cur.src) item.src = cur.src;
      }
    }
    return copy;
  }
  return { importFile, importMany, localMedia, remember, rememberMany, makeProxy, makeRawProxy, prepareNested, invalidateNested, preparePreview, prepareRawPreview, hdrPreviewStatus, rawPreviewStatus, restore, matches, matchFolder, forPremiere };
})();
