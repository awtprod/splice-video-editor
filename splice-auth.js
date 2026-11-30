// The page secret and signed media URLs (see server.py's docstring for the whole model).
//
// The launch link's response stored this launch's page secret in this tab's sessionStorage: a
// reload keeps it, but another tab, window or frame starts without it (a page on another port
// that frames the app gets an app with no secret), and nothing writes it to localStorage, which
// every document of this origin shares. The session cookie alone is not enough for the server:
// browsers send it to every server on 127.0.0.1, whatever the port. So:
// * same-origin fetches carry the secret as the X-Splice-Token header;
// * <video>, <audio>, <img>, <source> and download links cannot send a header, so their /media/
//   and export-file URLs get `splice-exp` and `splice-sig` query parameters: an HMAC-SHA256 of the
//   URL path and an expiry, keyed by the secret. This happens as the URL is set (the src/href
//   properties and setAttribute), and getAttribute() returns the URL as the editor set it, so the
//   editor's own comparisons of sources keep working. A media element whose signature expired is
//   reloaded at the same time with a fresh one.
window.SpliceAuth = (() => {
  const KEY = 'splice-session';
  let session = null;
  // Earlier versions also kept the secret in localStorage: remove that copy.
  try { localStorage.removeItem(KEY); } catch {}
  try {
    const value = JSON.parse(sessionStorage.getItem(KEY) || 'null');
    if (value && typeof value.token === 'string' && value.token) session = value;
  } catch {}
  const token = session?.token || '';
  const ttl = Number.isFinite(session?.mediaTtl) && session.mediaTtl >= 5 ? session.mediaTtl : 12 * 3600;

  // SHA-256 and HMAC (RFC 2104), synchronous so a URL can be signed where it is assigned.
  const K = new Uint32Array([
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2]);
  function sha256(bytes) {
    const length = bytes.length, padded = new Uint8Array(((length + 9 + 63) >> 6) << 6);
    padded.set(bytes); padded[length] = 0x80;
    const view = new DataView(padded.buffer);
    view.setUint32(padded.length - 8, Math.floor(length / 0x20000000));
    view.setUint32(padded.length - 4, (length << 3) >>> 0);
    const h = new Uint32Array([0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19]);
    const w = new Uint32Array(64);
    const rotr = (x, n) => (x >>> n) | (x << (32 - n));
    for (let offset = 0; offset < padded.length; offset += 64) {
      for (let i = 0; i < 16; i++) w[i] = view.getUint32(offset + i * 4);
      for (let i = 16; i < 64; i++) {
        const s0 = rotr(w[i - 15], 7) ^ rotr(w[i - 15], 18) ^ (w[i - 15] >>> 3);
        const s1 = rotr(w[i - 2], 17) ^ rotr(w[i - 2], 19) ^ (w[i - 2] >>> 10);
        w[i] = (w[i - 16] + s0 + w[i - 7] + s1) >>> 0;
      }
      let [a, b, c, d, e, f, g, k] = h;
      for (let i = 0; i < 64; i++) {
        const t1 = (k + (rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25)) + ((e & f) ^ (~e & g)) + K[i] + w[i]) >>> 0;
        const t2 = ((rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22)) + ((a & b) ^ (a & c) ^ (b & c))) >>> 0;
        k = g; g = f; f = e; e = (d + t1) >>> 0; d = c; c = b; b = a; a = (t1 + t2) >>> 0;
      }
      h[0] += a; h[1] += b; h[2] += c; h[3] += d; h[4] += e; h[5] += f; h[6] += g; h[7] += k;
    }
    const out = new Uint8Array(32), outView = new DataView(out.buffer);
    h.forEach((value, i) => outView.setUint32(i * 4, value));
    return out;
  }
  const encoder = new TextEncoder();
  const keyBlock = new Uint8Array(64);
  keyBlock.set(token.length > 64 ? sha256(encoder.encode(token)) : encoder.encode(token));
  const inner = keyBlock.map(byte => byte ^ 0x36), outer = keyBlock.map(byte => byte ^ 0x5c);
  function hmac(message) {
    const first = new Uint8Array(64 + message.length); first.set(inner); first.set(message, 64);
    const second = new Uint8Array(96); second.set(outer); second.set(sha256(first), 64);
    return sha256(second);
  }
  const base64url = bytes => btoa(String.fromCharCode(...bytes)).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
  const signature = (path, expires) => base64url(hmac(encoder.encode(path + '\n' + expires)));

  // URLs that need a signature: this origin's /media/ files and the export file and preview routes.
  const PROTECTED = /^\/(?:media\/|api\/exports\/[a-f0-9]{32}\/(?:file|preview)$)/;
  const SIGNED = /[?&]splice-exp=(\d+)&splice-sig=[A-Za-z0-9_-]+/;
  const signedFor = new Map();
  const now = () => Date.now() / 1000;
  function sign(value) {
    if (!token || typeof value !== 'string' || !value || SIGNED.test(value) || /^(?:blob|data):/i.test(value)) return value;
    let target;
    try { target = new URL(value, location.href); } catch { return value; }
    if (target.origin !== location.origin || !PROTECTED.test(target.pathname)) return value;
    const cached = signedFor.get(value);
    if (cached && cached.expires - now() > ttl / 2) return cached.url;
    const expires = Math.floor(now() + ttl);
    const hash = value.indexOf('#'), head = hash < 0 ? value : value.slice(0, hash), tail = hash < 0 ? '' : value.slice(hash);
    const url = head + (head.includes('?') ? '&' : '?') + 'splice-exp=' + expires + '&splice-sig=' +
      signature(target.pathname, expires) + tail;
    if (signedFor.size > 5000) signedFor.clear();
    signedFor.set(value, {url, expires});
    return url;
  }
  // The URL as the editor set it: the parameters sign() appended, removed.
  const unsign = value => typeof value === 'string' && SIGNED.test(value) ? value.replace(SIGNED, '') : value;
  const expiresOf = value => Number(SIGNED.exec(value || '')?.[1] || 0);

  if (token) {
    const nativeFetch = window.fetch.bind(window);
    window.fetch = (input, init = {}) => {
      const target = new URL(input instanceof Request ? input.url : String(input), location.href);
      if (target.origin !== location.origin) return nativeFetch(input, init);
      const headers = new Headers(init.headers ?? (input instanceof Request ? input.headers : undefined));
      headers.set('X-Splice-Token', token);
      return nativeFetch(input, {...init, headers});
    };
    const attributes = new Map([[HTMLMediaElement, 'src'], [HTMLSourceElement, 'src'], [HTMLImageElement, 'src'],
                                [HTMLAnchorElement, 'href']]);
    for (const [type, name] of attributes) {
      const property = Object.getOwnPropertyDescriptor(type.prototype, name);
      Object.defineProperty(type.prototype, name, {...property, set(value) { property.set.call(this, sign(String(value))); }});
    }
    const signs = (element, name) => {
      const lower = String(name).toLowerCase();
      for (const [type, attribute] of attributes) if (element instanceof type && attribute === lower) return true;
      return false;
    };
    const setAttribute = Element.prototype.setAttribute, getAttribute = Element.prototype.getAttribute;
    Element.prototype.setAttribute = function (name, value) {
      return setAttribute.call(this, name, signs(this, name) ? sign(String(value)) : value);
    };
    Element.prototype.getAttribute = function (name) {
      const value = getAttribute.call(this, name);
      return value !== null && signs(this, name) ? unsign(value) : value;
    };
    // An element kept past its URL's expiry fails its next range read: give it a fresh URL at the
    // same position and play state.
    document.addEventListener('error', event => {
      const element = event.target;
      if (!(element instanceof HTMLMediaElement || element instanceof HTMLImageElement)) return;
      const current = getAttribute.call(element, 'src');
      if (!current || !SIGNED.test(current) || expiresOf(current) - now() > 60) return;
      const original = unsign(current);
      signedFor.delete(original);
      if (element instanceof HTMLMediaElement) {
        const time = element.currentTime, paused = element.paused;
        element.addEventListener('loadedmetadata', () => {
          try { element.currentTime = time; } catch {}
          if (!paused) element.play().catch(() => {});
        }, {once: true});
      }
      element.src = original;
    }, true);
  } else {
    // No page secret in this tab (it was not opened by the launch link: a new tab, a frame, or
    // storage cleared): say how to get in instead of failing every request.
    const show = () => {
      if (document.getElementById('splice-auth-missing')) return;
      const notice = document.createElement('div');
      notice.id = 'splice-auth-missing';
      notice.setAttribute('role', 'alert');
      notice.style.cssText = 'position:fixed;inset:0;z-index:99999;display:grid;place-content:center;gap:12px;padding:32px;' +
        'background:#101112;color:#eee;font:15px/1.5 system-ui,sans-serif;text-align:center';
      notice.innerHTML = '<h1 style="font-size:22px;margin:0">Open Splice from its launch link</h1>' +
        '<p style="max-width:560px;margin:0">This tab does not have this Splice session\'s key: only the tab that ' +
        'opened the launch link does (reloading it keeps the key). Use the desktop ' +
        'launcher, or open the full one-time link that <code>python3 server.py</code> printed in its terminal ' +
        '(press Enter there for a new one).</p>';
      document.body.append(notice);
    };
    if (document.body) show(); else document.addEventListener('DOMContentLoaded', show);
  }
  // The engine check (engine-status.js): does the server answering here hold the engine key this
  // launch gave the page? It answers a fresh nonce with an HMAC by that key, which the page never
  // sends, so another program listening on the port cannot pass. (A tab from before engine keys
  // existed has none: it accepts any {"ok": true} from a server that took its secret.)
  const engineKey = typeof session?.engineKey === 'string' ? session.engineKey : '';
  async function provesEngine(nonce, proof) {
    if (!engineKey) return true;
    if (typeof proof !== 'string' || !crypto.subtle) return false;
    const key = await crypto.subtle.importKey('raw', encoder.encode(engineKey), {name: 'HMAC', hash: 'SHA-256'}, false, ['sign']);
    const expected = base64url(new Uint8Array(await crypto.subtle.sign('HMAC', key, encoder.encode('splice-ping\n' + nonce))));
    return expected.length === proof.length && expected === proof;
  }
  return {ready: !!token, sign, unsign, signature, provesEngine};
})();
