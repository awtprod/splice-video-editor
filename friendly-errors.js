// Plain messages for errors from FFmpeg, Python and the operating system.
//
// Export, proxy, media link, timeline interchange and camera RAW failures used to reach the user
// as the tool's own text ("[Errno 27] File too large", "Invalid data found when processing input",
// a traceback line, or nothing at all when FFmpeg was killed). explain() turns such text into what
// happened and what to do, and keeps the original for the "Details" disclosure. Text Splice wrote
// itself (it names no tool error) passes through unchanged.
window.SpliceErrors = (() => {
  const AREAS = {
    export: 'The export failed', proxy: 'The proxy could not be built', link: 'Splice could not link this media',
    interchange: 'The timeline could not be read or written', raw: 'The camera RAW file could not be decoded',
  };
  // In order: the first class whose pattern matches the text names the cause. (-1145393733 is
  // FFmpeg's AVERROR_INVALIDDATA, all that is left of a damaged file's error in a stderr tail.)
  const CLASSES = [
    {kind: 'disk-full', test: /no space left|disk (?:is )?full|errno 28\b|\bENOSPC\b|quota exceeded|not enough (?:disk )?space|QuotaExceededError|winerror 112\b/i,
      what: 'the disk is full', advice: 'Free some space on the drive it writes to, or choose another folder, then try again.'},
    // EFBIG / SIGXFSZ: the file reached the largest size the drive (FAT32: 4 GB) or the account allows.
    {kind: 'file-too-large', test: /file too large|errno 27\b|\bEFBIG\b|\bSIGXFSZ\b|file size limit/i,
      what: 'the file grew larger than that drive or account allows', advice: 'Export to a drive formatted for large files (not FAT32), or choose a smaller format or a shorter range, then try again.'},
    {kind: 'permission', test: /permission denied|errno 13\b|\bEACCES\b|\bEPERM\b|access is denied|operation not permitted|read-only file system|\bEROFS\b|winerror 5\b|not writable|cannot write to|is read-only/i,
      what: 'Splice is not allowed to use a file or folder there', advice: 'Choose a folder you can write to, or check the file’s permissions, then try again.'},
    {kind: 'missing', test: /no such file|errno 2\b|\bENOENT\b|cannot find the (?:file|path)|winerror [23]\b|file not found/i,
      what: 'a file it needs is missing', advice: 'Reconnect the drive or relink the media, then try again.'},
    {kind: 'memory', test: /MemoryError|cannot allocate memory|out of memory|\bENOMEM\b|bad_alloc/i,
      what: 'the computer ran out of memory', advice: 'Close other large apps, or use a smaller format or proxy, then try again.'},
    {kind: 'raw-decoder', test: /raw decoder|\bdcraw\b|braw-decode|redline|libraw|\bart-cli\b|rawtherapee|not an allowed decoder/i,
      what: 'the camera RAW decoder failed or is not installed', advice: 'Open File → RAW Decoders… to check the decoder, or transcode the clip first with the camera maker’s tool.'},
    {kind: 'codec', test: /unknown encoder|encoder not found|decoder \S+ not found|unsupported codec|codec not currently supported|no decoder|not supported by this ffmpeg|could not find tag for codec|unknown decoder/i,
      what: 'the installed FFmpeg cannot handle this format', advice: 'Choose another format or codec, or install a fuller FFmpeg build.'},
    {kind: 'unreadable', test: /invalid data found|moov atom not found|could not find codec parameters|error while decoding|unknown format|failed to read|end of file|header (?:missing|damaged)|not well-formed|mismatched tag|no element found|ParseError|JSONDecodeError|expecting value|unexpected end|corrupt|truncated|invalid (?:nal|frame|header)|not a valid|unrecognized file format|decode error rate|error decoding|error number -1145393733/i,
      what: 'the file is damaged or not in a format Splice understands', advice: 'Check that it opens in another app, or export it again from where it came from.'},
    {kind: 'engine', test: /failed to fetch|networkerror|load failed|econnrefused|connection (?:refused|reset)|err_connection/i,
      what: 'Splice’s engine did not answer', advice: 'It may have stopped: the banner at the top of the window says when it is back.'},
    {kind: 'timeout', test: /timed? ?out|TimeoutError|deadline exceeded/i,
      what: 'it took too long and was stopped', advice: 'Try again, perhaps with a shorter range; if the computer is busy, wait for other jobs to finish.'},
    {kind: 'stopped', test: /killed|signal \d+|sigkill|sigterm|exit(?:ed)? (?:with )?(?:code|status) -?\d+|returned non-zero|terminated unexpectedly|stopped unexpectedly|broken pipe/i,
      what: 'the encoder stopped before it finished', advice: 'Try again. If it keeps stopping, free some memory and disk space.'},
    {kind: 'internal', test: /traceback|\b(?:KeyError|TypeError|AttributeError|IndexError|ValueError|RuntimeError|OSError|AssertionError|ZeroDivisionError)\b|undefined is not|cannot read propert|is not a function|\[Errno -?\d+\]|@ 0x[0-9a-f]+\]/i,
      what: 'something went wrong inside Splice', advice: 'Try again. If it happens again, copy the details into a bug report.'},
  ];
  const sentence = text => text.charAt(0).toUpperCase() + text.slice(1);

  // {message, advice, detail, kind}: detail is the original text whenever it was rewritten.
  function explain(error, area = '') {
    const raw = String(error?.message ?? error ?? '').trim();
    const lead = AREAS[area] || 'That did not work';
    if (!raw) {
      // A job that ended without a word: in practice FFmpeg or a worker was killed.
      const stopped = CLASSES.find(entry => entry.kind === 'stopped');
      return {kind: 'stopped', message: `${lead}: ${stopped.what}.`, advice: stopped.advice, detail: '(no message: the process ended without saying why)'};
    }
    // "FFmpeg render failed:" with nothing after it: the tool ended without a word (killed).
    const found = CLASSES.find(entry => entry.test.test(raw)) || (/(?:failed|stopped|error)\s*:?\s*$/i.test(raw) ? STOPPED : null);
    if (!found) {
      // Splice's own words, shown as they are, except that no folder path is spelled out in the
      // plain message: only the last name of each, the full text behind Details.
      const plain = withoutPaths(raw);
      return {kind: '', message: plain, advice: '', detail: plain === raw ? '' : raw};
    }
    return {kind: found.kind, message: `${lead}: ${found.what}.`, advice: found.advice, detail: raw};
  }
  const STOPPED = CLASSES.find(entry => entry.kind === 'stopped');
  // "/var/tmp/x/scratch" -> "“scratch”", "C:\\Users\\me\\a.mov" -> "“a.mov”" (URLs are left alone).
  const PATH = /(^|[\s"'(\[=])((?:[A-Za-z]:[\\/]|\\\\|~?\/)(?:[^\s"'<>|\\/]+[\\/])+[^\s"'<>|\\/]*)/g;
  function withoutPaths(text) {
    return text.replace(PATH, (whole, before, found) => {
      const trimmed = found.replace(/[.,;:)\]]+$/, ''), rest = found.slice(trimmed.length);
      const name = trimmed.split(/[\\/]/).filter(Boolean).pop() || trimmed;
      return before + '“' + name + '”' + rest;
    });
  }
  // The error to throw for a failed API reply: the server's own {"error": "..."} text (never the raw
  // JSON body, an HTML error page or an empty string), else `fallback` with the HTTP status.
  async function responseError(response, fallback = 'Splice’s engine refused the request') {
    let text = '';
    try { text = await response.text(); } catch { /* an aborted or reset reply */ }
    let message = '';
    try { const body = JSON.parse(text); message = typeof body?.error === 'string' ? body.error : typeof body?.message === 'string' ? body.message : ''; }
    catch { if (text && text.length < 400 && !/^\s*</.test(text)) message = text.trim(); }
    const error = new Error(message || `${fallback} (HTTP ${response.status}).`);
    error.status = response.status;
    return error;
  }
  // One line, for a toast, a tooltip or a short status.
  const text = (error, area) => { const e = explain(error, area); return e.advice ? e.message + ' ' + e.advice : e.message; };
  // The message, its advice, and the original text behind "Details".
  function node(error, area) {
    const e = typeof error === 'object' && error && 'advice' in error && 'detail' in error ? error : explain(error, area);
    const box = document.createElement('div');
    box.className = 'friendly-error';
    if (e.kind) box.dataset.errorKind = e.kind;
    const message = document.createElement('span');
    message.className = 'friendly-message';
    message.textContent = e.message;
    box.append(message);
    if (e.advice) {
      const advice = document.createElement('span');
      advice.className = 'friendly-advice';
      advice.textContent = e.advice;
      box.append(advice);
    }
    if (e.detail) {
      const details = document.createElement('details'), summary = document.createElement('summary'), pre = document.createElement('pre');
      summary.textContent = 'Details';
      pre.textContent = e.detail;
      details.append(summary, pre);
      box.append(details);
    }
    return box;
  }
  // Put the explained error into a status element (replacing what it showed).
  function show(target, error, area) {
    if (!target) return;
    target.replaceChildren(node(error, area));
  }
  return {explain, text, node, show, responseError, withoutPaths, AREAS, kinds: CLASSES.map(entry => entry.kind)};
})();
