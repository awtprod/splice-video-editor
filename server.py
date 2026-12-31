"""Loopback server for the Splice editing workspace.

Who may use it. Browsers send a cookie for 127.0.0.1 to every server on 127.0.0.1, whatever its
port, so the session cookie alone must never be enough: another local web server the same browser
visits receives it. Every request for user data therefore needs all of:

* ``Host: 127.0.0.1:<port>`` and, when present, ``Origin: http://127.0.0.1:<port>`` (refuses DNS
  rebinding and pages on other origins). ``Sec-Fetch-Site``, when the browser sends it, must be
  ``same-origin`` or ``none``.
* The per-launch session cookie (HttpOnly, SameSite=Strict, named for the port). The only way to
  get it is the one-time launch link ``/?launch=<token>``: the desktop launcher opens it, and
  ``python3 server.py`` prints it.
* The per-launch page secret, which only the launch link's response hands out. That response
  stores it in the tab's sessionStorage, so no request a cookie holder can make returns it: the
  app page at ``/`` is the plain static shell. sessionStorage, unlike localStorage, belongs to one
  tab: a reload keeps it, but another tab, window or frame of the same origin starts without it
  (a page on another 127.0.0.1 port that frames the app gets an app with no secret). The page
  sends it as the ``X-Splice-Token`` header on every /api/ request (reads and writes) and on its
  own fetches of /media/.
* <video>, <audio>, <img> and download links cannot send a header. Their /media/ URLs (and the
  export file and preview routes) carry ``splice-exp`` and ``splice-sig`` instead: an HMAC-SHA256,
  keyed by the page secret, of the URL path and an expiry at most MEDIA_URL_TTL seconds away
  (splice-auth.js signs them in the page).

A cookie alone gets the static app shell and nothing else. Static files are only the app's own:
the files beside server.py and the assets/ folder, never an HTML page. The app page has exactly
two spellings, ``/`` and ``/index.html``, written just so: not percent-encoded (``/%69ndex.html``),
not after ``//`` and not in absolute form (``http://host/index.html``). Request targets must be in
origin form (``/path``, never ``//...`` or ``http://...``) and paths canonical: no encoded slash or
backslash, no empty, ``.`` or ``..`` segment (so no trailing slash) and, for static files, the
exact case of the file's name; anything else is a 404. A static file or API path may still be
percent-encoded (``/%73plice-auth.js`` is ``/splice-auth.js``): the same resource, with the same
headers and the same checks.

Every response, including errors, says it must not be framed (``X-Frame-Options: DENY`` and
``Content-Security-Policy: frame-ancestors 'none'``), sends no referrer and must not be
content-sniffed. The Content-Security-Policy also limits the app to its own scripts.

Routes live in GET_ROUTES and POST_ROUTES; add a route by decorating a
function with @get(path) or @post(path).
"""
import argparse
import base64
import hmac
import os
import re
import secrets
import shutil
import signal
import socket
import sys
from export_jobs import ExportJobs
import json
import hashlib
import mimetypes
import tempfile
import threading
import time
import subprocess
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import unquote, urlsplit, parse_qs, quote

from premiere import clip_marker_count, open_project, save_project

ROOT = Path(__file__).resolve().parent
from premiere import MEDIA_ROOT
import media_links
from media_proxy import audition_audio, decodable, describe, describe_path, nested_preview, proxy
from media_peaks import waveform
from resolve import http as resolve_http
import effects_engine

MAX_NATIVE_PROJECT = 50 * 1024 * 1024
# JSON also carries the base64 original graph plus the current editing model.
MAX_PROJECT = 112 * 1024 * 1024
MAX_MEDIA = 256 * 1024 ** 3
MAX_SMALL_BODY = 64 * 1024 * 1024
# Never '.html': the only page is the app's, served by _serve_app.
STATIC_EXTENSIONS = {'.css', '.js', '.svg', '.png', '.jpg', '.jpeg', '.webp', '.mp4', '.mov', '.webm', '.wav', '.mp3', '.m4a', '.mkv', '.aac', '.ogg', '.flac', '.avi', '.mxf', '.aiff', '.m4v', '.bmp', '.woff', '.woff2', '.ttf'}
TOKEN_HEADER = 'X-Splice-Token'
# Read by <video> elements and download links, which cannot send a header: a signed URL instead.
ELEMENT_ROUTES = re.compile(r'/api/exports/[a-f0-9]{32}/(?:file|preview)')
# How long a signed media URL works. The page signs each URL for this long and re-signs it when
# half of that has passed; a media element still holding an expired one is reloaded by the page.
MEDIA_URL_TTL = max(5, min(7 * 86400, int(os.environ.get('SPLICE_MEDIA_URL_TTL') or 12 * 3600)))
SIGNATURE_PARAMETERS = ('splice-exp', 'splice-sig')
# The app's own static files: these folders beside server.py, plus the files directly in it.
STATIC_FOLDERS = frozenset({'assets'})
FORBIDDEN_PAGE = (b'<!doctype html><meta charset="utf-8"><title>Splice</title>'
                  b'<h1>Open Splice from its launch link</h1>'
                  b'<p>For your security this address only works in the browser that opened Splice\'s one-time '
                  b'launch link. Use the desktop launcher, or open the full link that <code>python3 server.py</code> '
                  b'printed in its terminal (it ends in <code>?launch=</code> and a code).</p>'
                  b'<p>If that link was already used (for example before your browser restarted), press Enter in the '
                  b'terminal where <code>python3 server.py</code> is running, or on macOS and Linux send that process '
                  b'the USR1 signal (<code>kill -USR1</code> and its process id), and it prints a new one-time link. Only someone who '
                  b'can reach that terminal or signal that process can get one. You can also stop the server and start '
                  b'it again.</p>')
# Sent on every response (Handler.end_headers).
SECURITY_HEADERS = (('X-Frame-Options', 'DENY'), ('Referrer-Policy', 'no-referrer'), ('X-Content-Type-Options', 'nosniff'))
# The app's own scripts only (no inline script, no eval). Inline styles are allowed: the editor
# sets style attributes in markup it builds. Media and pictures can also be blob: and data: URLs
# (files restored from the browser's storage, generated thumbnails). Nothing may frame it.
CONTENT_SECURITY_POLICY = ("default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; "
                           "img-src 'self' data: blob:; media-src 'self' data: blob:; connect-src 'self' data: blob:; "
                           "font-src 'self' data:; worker-src 'self' blob:; object-src 'none'; base-uri 'none'; "
                           "form-action 'self'; frame-ancestors 'none'")
ENCODED_SLASH = re.compile(r'%2f', re.I)
LAUNCH_PARAMETER = re.compile(r'(launch=)[^&\s"]*')
SIGNATURE_PARAMETER = re.compile(r'(splice-sig=)[A-Za-z0-9_-]*')


def media_signature(secret, path, expires):
    """The signature a media URL carries: HMAC-SHA256 of its path and expiry, keyed by the page
    secret, base64url without padding (splice-auth.js computes the same in the page)."""
    digest = hmac.new(secret.encode(), f'{path}\n{int(expires)}'.encode(), hashlib.sha256).digest()
    return base64.urlsafe_b64encode(digest).rstrip(b'=').decode()


def sign_media_url(secret, url, ttl=None, now=None):
    """``url`` (a /media/ or export URL path, optionally with a query) with a signature appended."""
    expires = int((now or time.time()) + (MEDIA_URL_TTL if ttl is None else ttl))
    path = urlsplit(url).path
    return f"{url}{'&' if '?' in url else '?'}splice-exp={expires}&splice-sig={media_signature(secret, path, expires)}"


def launch_page(secret, nonce, engine_key=''):
    """The launch link's response: it stores the page secret in this tab's sessionStorage and
    opens the app. No other response contains the secret. Its one inline script runs by ``nonce``
    (its Content-Security-Policy allows no other script). ``engine_key`` is the key this server
    proves itself with to /api/ping (engine-status.js): the page keeps it and never sends it."""
    data = json.dumps({'token': secret, 'mediaTtl': MEDIA_URL_TTL, **({'engineKey': engine_key} if engine_key else {})}).replace('<', '\\u003c')
    return ('<!doctype html><meta charset="utf-8"><title>Splice</title>'
            '<script nonce="' + nonce + '">(function(){var d=' + data + ';'
            'try{sessionStorage.setItem("splice-session",JSON.stringify(d))}catch(e){}location.replace("/")})()</script>'
            '<noscript>Splice needs JavaScript.</noscript>').encode()


def launch_policy(nonce):
    """The launch page's Content-Security-Policy: its own inline script, nothing else."""
    return (f"default-src 'none'; script-src 'nonce-{nonce}'; base-uri 'none'; form-action 'none'; "
            "frame-ancestors 'none'")


def canonical_path(raw):
    """The decoded path of a request whose path is canonical, else None: no encoded slash, no
    NUL, and no empty, '.' or '..' segment (so no '//' and no trailing slash), whether written
    plainly or percent-encoded. No backslash either, plain or encoded (Windows reads it as a
    separator), except under /media/ on POSIX, where it can be part of a file's name; media_links
    resolves those paths and keeps them inside their folders."""
    if not raw.startswith('/') or ENCODED_SLASH.search(raw):
        return None
    try:
        path = unquote(raw, errors='strict') if '%' in raw else raw
    except UnicodeDecodeError:
        return None
    if path == '/':
        return path
    if '\x00' in path or ('\\' in path and (os.name == 'nt' or not raw.startswith('/media/'))):
        return None
    if any(part in ('', '.', '..') for part in path[1:].split('/')):
        return None
    return path


GET_ROUTES = {}
POST_ROUTES = {}


def get(path):
    def register(function):
        GET_ROUTES[path] = function
        return function
    return register


def post(path, limit=MAX_PROJECT, stream=False):
    """``stream`` handlers read the request body themselves."""
    def register(function):
        POST_ROUTES[path] = (function, limit, stream)
        return function
    return register


def _query_int(query, name, default):
    value = query.get(name, [None])[0]
    if value is None or value == '':
        return default
    if not re.fullmatch(r'-?\d{1,9}', value):
        raise ValueError(f'Invalid {name}')
    return int(value)


def _json_body(body):
    payload = json.loads(body)
    if not isinstance(payload, dict):
        raise ValueError('Expected a JSON object')
    return payload


def engine_proof(key, nonce):
    """HMAC-SHA256 of the page's ping nonce by this launch's engine key, base64url."""
    digest = hmac.new(key.encode(), b'splice-ping\n' + nonce.encode(), hashlib.sha256).digest()
    return base64.urlsafe_b64encode(digest).rstrip(b'=').decode()


@get('/api/ping')
def ping(handler, query):
    """The page's check that its engine is still the one it opened from (engine-status.js). Only
    this server passes: it answers the page's nonce with an HMAC by the engine key it gave that
    page when it opened, which the page never sends, so another program on the port cannot forge it.
    A stopped server does not answer, and a restarted one refuses the old page secret (403)."""
    nonce = query.get('nonce', [''])[0]
    if not re.fullmatch(r'[A-Za-z0-9_-]{16,64}', nonce):
        raise ValueError('Expected a ping nonce')
    handler._json(200, {'ok': True, 'proof': engine_proof(handler.server.engine_key, nonce)})


@get('/api/media/info')
def media_info(handler, query):
    handler._json(200, describe(query.get('src', [''])[0]))


@get('/api/media/waveform')
def media_waveform(handler, query):
    handler._json(200, {'peaks': waveform(query.get('src', [''])[0], _query_int(query, 'stream', 0))})


@get('/api/media/audition')
def media_audition(handler, query):
    try:
        rate = float(query.get('rate', ['1'])[0])
    except ValueError:
        raise ValueError('Invalid audio preview speed') from None
    audio = audition_audio(query.get('src', [''])[0], _query_int(query, 'index', -1), rate,
                           query.get('reverse', ['0'])[0] == '1', _query_int(query, 'stream', 0))
    handler._reply(200, audio, 'audio/wav')


STABILIZER = effects_engine.Stabilizer()


@get('/api/effects/capabilities')
def effects_capabilities(handler, query):
    available = effects_engine.vidstab_available()
    handler._json(200, {'vidstab': available, 'message': '' if available else effects_engine.VIDSTAB_MISSING})


@post('/api/effects/stabilize', limit=MAX_SMALL_BODY)
def effects_stabilize(handler, body):
    """Start (or look up) the motion analysis of a source range; it runs in the background."""
    payload = _json_body(body)
    handler._json(200, STABILIZER.start(payload.get('src', ''), payload.get('in'), payload.get('out')))


@get('/api/effects/stabilize')
def effects_stabilize_status(handler, query):
    try:
        handler._json(200, STABILIZER.status(query.get('id', [''])[0]))
    except KeyError as error:
        handler._json(404, {'error': str(error.args[0])})


@post('/api/effects/stabilize/cancel', limit=MAX_SMALL_BODY)
def effects_stabilize_cancel(handler, body):
    """Stop an analysis no clip uses any more (the editor asks on Reset and when clips are deleted)."""
    payload = _json_body(body)
    handler._json(200, STABILIZER.cancel(payload.get('id')))


@post('/api/effects/stabilize/preview', limit=MAX_SMALL_BODY)
def effects_stabilize_preview(handler, body):
    payload = _json_body(body)
    handler._json(200, STABILIZER.preview(payload.get('id'), payload.get('settings') or {}))


@get('/api/files')
def browse_files(handler, query):
    handler._json(200, media_links.browse(query.get('path', [''])[0]))


@get('/api/media/cache')
def media_cache(handler, query):
    handler._json(200, media_links.cache_report())


@post('/api/media/cache/prune')
def prune_cache(handler, body):
    """Derived files (proxies, previews) only. Imported copies are deleted
    one by one through /api/media/cache/delete."""
    payload = _json_body(body)
    handler._json(200, media_links.prune(payload.get('referenced')))


@post('/api/media/cache/delete')
def delete_cache_entries(handler, body):
    payload = _json_body(body)
    if payload.get('confirm') is not True:
        raise ValueError('Confirm that imported copies cannot be rebuilt')
    handler._json(200, media_links.delete_entries(payload.get('ids')))


@post('/api/media/links/forget')
def forget_links(handler, body):
    """Forget linked originals (the files are not touched): the listed ids,
    or every link the listed project sources do not use."""
    payload = _json_body(body)
    if isinstance(payload.get('ids'), list):
        removed = media_links.forget(payload['ids'])
    else:
        removed = media_links.forget_unreferenced(payload.get('referenced'))
    handler._json(200, {'forgotten': len(removed)})


@post('/api/media/link', limit=MAX_SMALL_BODY)
def link_media(handler, body):
    """Reference user-picked originals in place. No bytes are copied. The
    registry is written once for the whole batch."""
    payload = _json_body(body)
    if isinstance(payload.get('folder'), str):
        chosen = media_links.folder_files(payload['folder'])
    else:
        paths = payload.get('paths')
        if not isinstance(paths, list) or not 0 < len(paths) <= media_links.MAX_LINK_BATCH:
            raise ValueError(f'Choose between 1 and {media_links.MAX_LINK_BATCH} files')
        chosen = [(path, None) for path in paths]
    results = media_links.link_many([path for path, _ in chosen], validate=decodable, workers=PROBE_WORKERS)
    linked = [{**result, 'name': Path(result['sourcePath']).name if 'sourcePath' in result else Path(str(path)).name,
               'relativePath': relative} for result, (path, relative) in zip(results, chosen)]
    if payload.get('describe') is True:
        # Metadata only, read in parallel: the editor adds the clips at once and proxies are built
        # afterwards by the background ingest queue (/api/ingest/...).
        def info(entry):
            if 'error' in entry:
                return entry
            try:
                return {**entry, 'info': describe_path(entry['sourcePath'])}
            except (ValueError, OSError, subprocess.SubprocessError) as error:
                return {**entry, 'error': str(error)}
        with ThreadPoolExecutor(PROBE_WORKERS) as pool:
            linked = list(pool.map(info, linked))
    handler._json(200, {'files': linked, 'notice': media_links.recovery_notice()})


# Files probed at once while linking (ffprobe is mostly waiting on the disk).
PROBE_WORKERS = max(4, min(16, os.cpu_count() or 4))


def _ingest(handler):
    return handler.server.proxies


@post('/api/ingest/enqueue', limit=MAX_SMALL_BODY)
def ingest_enqueue(handler, body):
    """Queue background edit proxies for linked sources; returns one job (or 'none') per source."""
    handler._json(200, {'jobs': _ingest(handler).enqueue(_json_body(body).get('sources')),
                        'settings': _ingest(handler).settings()})


@get('/api/ingest/jobs')
def ingest_jobs(handler, query):
    handler._json(200, _ingest(handler).list())


@post('/api/ingest/cancel', limit=MAX_SMALL_BODY)
def ingest_cancel(handler, body):
    """Cancel the listed jobs, or every job with ``{"all": true}``; with ``{"superseded": true}``
    only those that are proxies for a clip's own RAW settings (newer settings replaced them).
    Returns once the cancelled encoders' processes are gone and their partial files removed."""
    payload = _json_body(body)
    queue = _ingest(handler)
    if payload.get('all') is True:
        handler._json(200, queue.cancel(None))
    else:
        handler._json(200, queue.cancel(queue.ids(payload.get('ids')), previews_only=payload.get('superseded') is True))


@post('/api/ingest/retry', limit=MAX_SMALL_BODY)
def ingest_retry(handler, body):
    handler._json(200, _ingest(handler).retry(_json_body(body).get('ids')))


@get('/api/ingest/settings')
def ingest_settings(handler, query):
    handler._json(200, _ingest(handler).settings())


@post('/api/ingest/settings', limit=MAX_SMALL_BODY)
def ingest_settings_save(handler, body):
    handler._json(200, _ingest(handler).set_settings(_json_body(body)))


@post('/api/media/upload', limit=MAX_MEDIA, stream=True)
def upload_media(handler, length, query):
    name = Path(query.get('name', ['media'])[0]).name
    if not name or name in ('.', '..') or len(name) > 255:
        raise ValueError('Invalid file name')
    MEDIA_ROOT.mkdir(mode=0o700, parents=True, exist_ok=True)
    if shutil.disk_usage(MEDIA_ROOT).free < length + 512 * 1024 ** 2:
        raise ValueError('There is insufficient local space to import this file')
    digest = hashlib.sha256()
    with tempfile.TemporaryDirectory(dir=MEDIA_ROOT, prefix='.import-') as staging:
        temporary = Path(staging) / ('upload' + Path(name).suffix.lower())
        with temporary.open('wb') as sink:
            remaining = length
            while remaining:
                chunk = handler.rfile.read(min(1024 * 1024, remaining))
                if not chunk:
                    raise ValueError('Incomplete upload')
                digest.update(chunk)
                sink.write(chunk)
                remaining -= len(chunk)
        decodable(temporary, name)
        directory = MEDIA_ROOT / digest.hexdigest()[:32]
        directory.mkdir(mode=0o700, exist_ok=True)
        media_links.mark(directory, 'import')
        destination = directory / name
        try:
            os.link(temporary, destination)
        except FileExistsError:
            pass  # Identical bytes and filename already imported.
    handler._json(200, {'src': '/media/' + directory.name + '/' + quote(name, safe=''), 'path': str(destination)})


@post('/api/media/nested-preview')
def media_nested_preview(handler, body):
    payload = _json_body(body)
    handler._json(200, {'src': nested_preview(payload['project'], payload.get('minimumDuration', 0))})


@post('/api/media/proxy')
def media_proxy_route(handler, body):
    payload = _json_body(body)
    handler._json(200, {'src': proxy(payload['src'], seek_optimized=payload.get('seekOptimized') is True,
                                     audio_stream=payload.get('audioStream'),
                                     grading_data=payload.get('gradingData') is True,
                                     raw_settings=payload.get('rawSettings'))})


@get('/api/raw/decoders')
def raw_decoders_route(handler, query):
    import raw_decode
    handler._json(200, raw_decode.decoder_status())


@post('/api/raw/settings', limit=MAX_SMALL_BODY)
def raw_settings_route(handler, body):
    """Save decoder paths (validated: absolute, existing, executable or a shared library, no
    shell metacharacters) to raw-decoders.json in Splice's user data folder."""
    import raw_decode
    payload = _json_body(body)
    if not isinstance(payload.get('paths'), dict):
        raise ValueError('Expected a paths object mapping decoder ids to executable or library paths')
    raw_decode.save_decoder_config(payload['paths'])
    handler._json(200, raw_decode.decoder_status())


@post('/api/raw/preview', limit=MAX_SMALL_BODY)
def raw_preview_route(handler, body):
    """Re-decode a camera RAW source's playback proxy with new RAW settings (cached per setting)."""
    import raw_decode
    payload = _json_body(body)
    info = describe(payload.get('src'))
    if not info.get('raw'):
        raise ValueError('This source is not camera RAW')
    settings = raw_decode.normalize_raw_settings(payload.get('rawSettings'), fmt=info['rawFormat'],
                                                 defaults=info.get('rawDefaults'))
    src = proxy(payload['src'], seek_optimized=payload.get('seekOptimized') is True,
                audio_stream=payload.get('audioStream'), raw_settings=settings)
    handler._json(200, {'src': src, 'rawSettings': settings})


@post('/api/audio/sync', limit=MAX_SMALL_BODY)
def audio_sync(handler, body):
    from audio_sync import sync_pairs
    handler._json(200, {'results': sync_pairs(_json_body(body))})


@post('/api/exports')
def start_export(handler, body):
    payload = _json_body(body)
    handler._json(202, {'id': handler.server.jobs.start(payload['project'], payload.get('options', {}))})


# Delivery formats, presets and the render queue (delivery.py, render_queue.py).
_queue_lock = threading.Lock()


def _render_queue(handler):
    with _queue_lock:
        if handler.server.closing:
            raise ValueError('The server is shutting down')
        if getattr(handler.server, 'render_queue', None) is None:
            from render_queue import RenderQueue
            handler.server.render_queue = RenderQueue(handler.server.jobs)
        return handler.server.render_queue


@get('/api/delivery/capabilities')
def delivery_capabilities(handler, query):
    import delivery, render_queue
    presets, problems = delivery.load_user_presets()
    handler._json(200, {**delivery.describe(), 'machine': delivery.capabilities(refresh=query.get('refresh') == ['1']),
                        'presets': delivery.BUILTIN_PRESETS, 'userPresets': presets, 'presetProblems': problems,
                        'folder': str(render_queue.default_folder())})


@post('/api/delivery/check', limit=MAX_SMALL_BODY)
def delivery_check(handler, body):
    import delivery
    payload = _json_body(body)
    sequence = payload.get('sequence') or {}
    if not isinstance(sequence, dict):
        raise ValueError('Invalid sequence')
    spec = delivery.normalize(payload.get('options'))
    width, height, fps = sequence.get('width'), sequence.get('height'), sequence.get('fps')
    sized = all(isinstance(v, (int, float)) and not isinstance(v, bool) and v > 0 for v in (width, height, fps))
    handler._json(200, {'unavailable': delivery.unavailable_reason(payload['options']),
                        'problems': delivery.frame_problems(spec, int(width), int(height), fps) if sized and spec['kind'] != 'audio' else [],
                        'conversions': delivery.conversions(spec, int(width), int(height), fps) if sized and spec['kind'] != 'audio' else []})


@post('/api/delivery/presets', limit=MAX_SMALL_BODY)
def delivery_presets(handler, body):
    import delivery
    handler._json(200, {'userPresets': delivery.save_user_presets(_json_body(body).get('presets'))})


@post('/api/delivery/presets/import', limit=MAX_SMALL_BODY)
def delivery_presets_import(handler, body):
    import delivery
    handler._json(200, {'presets': delivery.import_presets(_json_body(body).get('text'))})


@get('/api/queue')
def queue_list(handler, query):
    handler._json(200, _render_queue(handler).list())


@post('/api/queue')
def queue_add(handler, body):
    from render_queue import ConflictError
    payload = _json_body(body)
    try:
        ids = _render_queue(handler).add(payload['project'], payload.get('jobs'), folder=payload.get('folder'),
                                         overwrite=payload.get('overwrite', False))
    except ConflictError as error:
        handler._json(409, {'error': str(error), 'conflict': True})
        return
    handler._json(202, {'ids': ids})


@post('/api/queue/turnover')
def queue_turnover(handler, body):
    from render_queue import ConflictError
    payload = _json_body(body)
    try:
        ids = _render_queue(handler).add_turnover(payload['project'], formats=payload.get('formats'), movie=payload.get('movie', 'h264'),
                                                  name=payload.get('name'), folder=payload.get('folder'),
                                                  overwrite=payload.get('overwrite', False), span=payload.get('range'),
                                                  audio_edl=payload.get('audioEdl', False), aaf=payload.get('aaf'))
    except ConflictError as error:
        handler._json(409, {'error': str(error), 'conflict': True})
        return
    handler._json(202, {'ids': ids})


@post('/api/queue/action', limit=MAX_SMALL_BODY)
def queue_action(handler, body):
    payload = _json_body(body)
    try:
        handler._json(200, _render_queue(handler).action(payload.get('id'), payload.get('action')))
    except KeyError:
        handler._json(404, {'error': 'Unknown queue job'})


@post('/api/queue/pause', limit=MAX_SMALL_BODY)
def queue_pause(handler, body):
    queue = _render_queue(handler)
    queue.set_paused(_json_body(body).get('paused'))
    handler._json(200, queue.list())


@post('/api/queue/reveal', limit=MAX_SMALL_BODY)
def queue_reveal(handler, body):
    try:
        handler._json(200, {'path': _render_queue(handler).reveal(_json_body(body).get('id'))})
    except KeyError:
        handler._json(404, {'error': 'Unknown queue job'})


@post('/api/premiere/sequence')
def premiere_sequence(handler, body):
    payload = _json_body(body)
    original = save_project(payload['project'])
    handler._json(200, {'project': open_project(original, payload['index']),
                        'lostClipMarkers': clip_marker_count(payload['project'])})


@post('/api/premiere/save')
def premiere_save(handler, body):
    project = _json_body(body)['project']
    data = save_project(project)
    handler.send_response(200)
    handler.send_header('Content-Type', 'application/octet-stream')
    # A Premiere project has no clip markers: how many this save dropped.
    handler.send_header('X-Splice-Lost-Clip-Markers', str(clip_marker_count(project)))
    handler.send_header('Content-Disposition', 'attachment; filename="project.prproj"')
    handler.send_header('Content-Length', str(len(data)))
    handler.send_header('Cache-Control', 'no-store')
    handler.end_headers()
    handler.wfile.write(data)


@post('/api/premiere/open', limit=MAX_NATIVE_PROJECT + 1024 * 1024)
def premiere_open(handler, body):
    content_type = handler.headers.get('Content-Type', '')
    if not content_type.startswith('multipart/form-data;') or 'boundary=' not in content_type:
        raise ValueError('Expected a file upload')
    from email.parser import BytesParser
    from email.policy import default
    message = BytesParser(policy=default).parsebytes(b'MIME-Version: 1.0\r\nContent-Type: ' + content_type.encode() + b'\r\n\r\n' + body)
    part = next((p for p in message.iter_parts() if p.get_param('name', header='content-disposition') == 'file'), None)
    if part is None:
        raise ValueError('Missing file')
    handler._json(200, {'project': open_project(part.get_payload(decode=True))})


def _interchange(handler, action, body):
    from interchange.api import handle
    handler._json(200, handle(action, _json_body(body)))


@post('/api/interchange/export')
def interchange_export(handler, body):
    """Timeline files (FCPXML, FCP 7 XML, EDL, OTIO), the report and an optional turnover zip."""
    _interchange(handler, 'export', body)


@post('/api/interchange/import')
def interchange_import(handler, body):
    """A timeline file as a new project; media found on this machine is linked in place."""
    _interchange(handler, 'import', body)


@post('/api/interchange/cancel')
def interchange_cancel(handler, body):
    _interchange(handler, 'cancel', body)


# DaVinci Resolve projects (package resolve/). The .drp body is read by the handler, which also
# takes the timeline from the query string.
@post('/api/resolve/open', limit=resolve_http.MAX_DRP_BYTES, stream=True)
def resolve_open(handler, length, query):
    resolve_http.open_route(handler, length, query)


@post('/api/resolve/library/list', limit=resolve_http.MAX_JSON)
def resolve_library_list(handler, body):
    resolve_http.library_list_route(handler, body)


@post('/api/resolve/library/open', limit=resolve_http.MAX_JSON)
def resolve_library_open(handler, body):
    resolve_http.library_open_route(handler, body)


@post('/api/resolve/seed', limit=resolve_http.MAX_DRP_BYTES, stream=True)
def resolve_seed(handler, length, query):
    resolve_http.seed_route(handler, length, query)


@post('/api/resolve/library/save', limit=resolve_http.MAX_SAVE_JSON)
def resolve_library_save(handler, body):
    resolve_http.save_route(handler, body)


class Handler(BaseHTTPRequestHandler):
    _policy = None  # A Content-Security-Policy for the next response only (the launch page's).
    # A request line http.server cannot parse (no or a bad HTTP version) gets an HTTP/1.0 error
    # reply with headers, the security headers included, instead of a bare HTTP/0.9 body.
    default_request_version = 'HTTP/1.0'

    def handle_one_request(self):
        """A client that went away (a reload or a cancelled fetch; Windows reports it as
        ConnectionAbortedError) has nobody left to answer, so it is not a server error."""
        try:
            super().handle_one_request()
        except ConnectionError:
            self.close_connection = True

    def end_headers(self):
        """Every response, errors included, carries the anti-framing and no-sniff headers."""
        for name, value in SECURITY_HEADERS:
            self.send_header(name, value)
        self.send_header('Content-Security-Policy', self._policy or CONTENT_SECURITY_POLICY)
        self._policy = None
        super().end_headers()

    def _reply(self, status, data, content_type, headers=()):
        self.send_response(status)
        self.send_header('Content-Type', content_type)
        self.send_header('Content-Length', str(len(data)))
        self.send_header('Cache-Control', 'no-store')
        for name, value in headers:
            self.send_header(name, value)
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(data)

    def _json(self, status, payload):
        """Every JSON reply goes through here, and is strict JSON: NaN or Infinity (Python's
        json writes them, a browser's JSON.parse rejects them) becomes a 500 with a message."""
        try:
            data = json.dumps(payload, allow_nan=False)
        except ValueError:
            status, data = 500, json.dumps({'error': 'Splice computed a number that is not finite (infinite or '
                                                     'undefined) for this reply, so it sent none.'})
        self._reply(status, data.encode(), 'application/json')

    def _target(self):
        """The request target as the client sent it. http.server rewrites a leading '//' in
        self.path to '/', which would turn //index.html into a second spelling of the app page."""
        words = self.requestline.split()
        return words[1] if len(words) >= 2 else self.path

    def _origin_form(self):
        """The request target if it is in origin form (``/path?query``), else None. http.server
        also takes ``//host/path`` and absolute form (``http://host/path``), other spellings of
        every path, which browsers never send to a server that is not their proxy."""
        target = self._target()
        return target if target.startswith('/') and not target.startswith('//') else None

    def _local_request(self):
        host = self.headers.get('Host', '')
        origin = self.headers.get('Origin')
        expected = f'127.0.0.1:{self.server.server_port}'
        return host == expected and (origin is None or origin == f'http://{expected}')

    def _same_site_fetch(self):
        return self.headers.get('Sec-Fetch-Site') in (None, 'same-origin', 'none')

    def _session(self):
        """Any cookie named like ours holding this launch's session. Parsed
        by hand: cookies on 127.0.0.1 are shared by every local port, and
        http.cookies stops at the first value another app formats loosely
        (JSON, spaces, non-ASCII), which would lock Splice out."""
        expected = self.server.session.encode()
        found = False
        for header in self.headers.get_all('Cookie') or ():
            for pair in header.split(';'):
                name, separator, value = pair.partition('=')
                if separator and name.strip() == self.server.cookie_name:
                    value = value.strip().strip('"').encode('utf-8', 'surrogateescape')
                    found = hmac.compare_digest(value, expected) or found
        return found

    def log_message(self, format, *args):
        # Launch links are secrets until used: never write them to the log.
        super().log_message('%s', SIGNATURE_PARAMETER.sub(r'\1…', LAUNCH_PARAMETER.sub(r'\1…', format % args)))

    def _page_secret(self):
        token = self.headers.get(TOKEN_HEADER, '')
        return hmac.compare_digest(token.encode('utf-8', 'replace'), self.server.page_token.encode())

    def _signed(self, raw_path, query):
        """A media element's URL: a signature of this path, by this launch's page secret, unexpired."""
        expires, signature = (query.get(name, [''])[0] for name in SIGNATURE_PARAMETERS)
        if not re.fullmatch(r'\d{1,12}', expires) or not re.fullmatch(r'[A-Za-z0-9_-]{43}', signature):
            return False
        now = time.time()
        if not now <= int(expires) <= now + MEDIA_URL_TTL + 300:
            return False
        expected = media_signature(self.server.page_token, raw_path, int(expires))
        return hmac.compare_digest(signature.encode(), expected.encode())

    def _authorized(self, path, raw_path=None, query=None):
        """Every /api/ route and every /media/ file: this origin, the session cookie, and the page
        secret (the header, or for media elements and download links a signed URL)."""
        if not (self._local_request() and self._same_site_fetch() and self._session()):
            return False
        if self._page_secret():
            return True
        if path.startswith('/media/') or ELEMENT_ROUTES.fullmatch(path):
            return self._signed(raw_path or path, query or {})
        return False

    def _refuse(self, path):
        if path.startswith('/api/'):
            self._json(403, {'error': 'Splice refused a request that did not come from its own window.'})
        else:
            self.send_error(403)

    def do_HEAD(self):
        self.do_GET()

    def do_GET(self):
        if not self._local_request():
            self.send_error(403)
            return
        target = self._origin_form()
        parts = urlsplit(target or '')
        path = canonical_path(parts.path) if target else None
        if path is None:
            self.send_error(404)
            return
        query = parse_qs(parts.query)
        if path in ('/', '/index.html'):
            if parts.path != path:  # /%69ndex.html: no second spelling of the app page
                self.send_error(404)
                return
            self._serve_app(query)
            return
        protected = path.startswith('/api/') or path.startswith('/media/')
        if protected and not self._authorized(path, parts.path, query):
            self._refuse(path)
            return
        route = GET_ROUTES.get(path)
        if route:
            try:
                route(self, query)
            except ConnectionError:
                return
            except (ValueError, OSError, TimeoutError, RuntimeError, subprocess.SubprocessError) as error:
                self._json(422, {'error': str(error)})
            return
        job = re.fullmatch(r'/api/exports/([a-f0-9]{32})(/file|/preview)?', path)
        if job:
            try:
                if job.group(2):
                    with self.server.jobs.open_file(job.group(1)) as source:
                        spec = self.server.jobs.status(job.group(1))
                        filename = Path(query.get('name', ['Splice export.' + spec['extension']])[0]).name
                        disposition = "attachment; filename*=UTF-8''" + quote(filename, safe='') if job.group(2) == '/file' else None
                        self._serve_file(source, spec['mime'], disposition)
                else:
                    self._json(200, self.server.jobs.status(job.group(1)))
            except KeyError:
                self._json(404, {'error': 'Export expired'})
            except ValueError as error:
                self._json(409, {'error': str(error)})
            return
        if path.startswith('/media/'):
            # Managed copies and proxies, or originals the user linked.
            try:
                source = media_links.open_media(parts.path)
            except (ValueError, OSError):
                self.send_error(404)
                return
        else:
            target = self._static(path)
            if target is None:
                self.send_error(404)
                return
            source = target.open('rb')
        with source:
            mime = mimetypes.guess_type(Path(source.name).name)[0] or 'application/octet-stream'
            if path.startswith('/media/') and (not mime.startswith(('video/', 'audio/', 'image/')) or mime == 'image/svg+xml'):
                mime = 'application/octet-stream'  # User files never render as pages on this origin.
            self._serve_file(source, mime)

    @staticmethod
    def _static(path):
        """The app's own file at the canonical request ``path``, or None. Only files directly beside
        server.py and under STATIC_FOLDERS, never a development checkout's node_modules, tests, docs
        or packaging folders (their pages and scripts would run as this origin), never an HTML page,
        and only by the exact name: on a case-insensitive file system /INDEX.HTML or /Studio.CSS
        would otherwise reach a file under a second name."""
        parts = path.lstrip('/').split('/')
        if not parts or not all(parts) or any(part.startswith('.') for part in parts):
            return None
        if not (len(parts) == 1 or parts[0] in STATIC_FOLDERS):
            return None
        if Path(parts[-1]).suffix.lower() not in STATIC_EXTENSIONS:
            return None
        folder = ROOT
        for part in parts:
            try:
                if part not in os.listdir(folder):
                    return None
            except OSError:
                return None
            folder = folder / part
        target = folder.resolve()
        if not target.is_relative_to(ROOT) or not target.is_file() or target.suffix.lower() not in STATIC_EXTENSIONS:
            return None
        return target

    def _serve_app(self, query):
        """The only responses that hand out the session cookie (the one-time
        launch link) and the page token (the app page, to that cookie)."""
        server = self.server
        launch = query.get('launch', [''])[0]
        page_headers = []  # end_headers adds the anti-framing and referrer headers to every response.
        if launch:
            if server.claim_launch(launch):
                # The token is the proof, so a browser that sends no
                # Sec-Fetch headers (Safari < 16.4, Firefox < 90) can launch. The page stores the
                # page secret and continues to / as a same-origin navigation, which also carries the
                # SameSite=Strict cookie after a cross-site launch (the desktop launcher's file).
                cookie = [('Set-Cookie', server.cookie())]
                nonce = secrets.token_urlsafe(18)
                self._policy = launch_policy(nonce)
                self._reply(200, launch_page(server.page_token, nonce, server.engine_key), 'text/html; charset=utf-8',
                            cookie + page_headers)
            elif self._session() and self._same_site_fetch():
                # The printed link opened again in the browser that used it.
                self._reply(303, b'', 'text/plain', [('Location', '/')] + page_headers)
            else:
                self._reply(403, FORBIDDEN_PAGE, 'text/html; charset=utf-8', page_headers)
            return
        if not (self._session() and self._same_site_fetch()):
            self._reply(403, FORBIDDEN_PAGE, 'text/html; charset=utf-8', page_headers)
            return
        # The static shell only: the page secret is already in this tab's sessionStorage (the
        # launch link put it there), and a request carrying just the cookie must not learn it.
        self._reply(200, (ROOT / 'index.html').read_bytes(), 'text/html; charset=utf-8', page_headers)

    def _serve_file(self, source, mime, disposition=None):
        size = os.fstat(source.fileno()).st_size
        start, end = 0, size - 1
        header = self.headers.get('Range', '')
        if header:
            match = re.fullmatch(r'bytes=(\d*)-(\d*)', header)
            if match:
                lower, upper = match.groups()
                if lower:
                    start = int(lower)
                    end = min(int(upper), end) if upper else end
                elif upper:
                    start = max(0, size - int(upper))
            if not match or not any(match.groups()) or start > end:
                self.send_response(416)
                self.send_header('Content-Range', f'bytes */{size}')
                self.send_header('Content-Length', '0')
                self.end_headers()
                return
        self.send_response(206 if header else 200)
        self.send_header('Content-Type', mime)
        self.send_header('Accept-Ranges', 'bytes')
        if disposition:
            self.send_header('Content-Disposition', disposition)
        if header:
            self.send_header('Content-Range', f'bytes {start}-{end}/{size}')
        self.send_header('Content-Length', str(end - start + 1))
        self.end_headers()
        if self.command == 'HEAD':
            return
        source.seek(start)
        remaining = end - start + 1
        try:
            while remaining:
                chunk = source.read(min(1024 * 1024, remaining))
                if not chunk:
                    break
                self.wfile.write(chunk)
                remaining -= len(chunk)
        except ConnectionError:
            return  # Browsers cancel range reads during seeks.

    def do_POST(self):
        if not self._local_request():
            self.send_error(403)
            return
        self.connection.settimeout(15)
        target = self._origin_form()
        parts = urlsplit(target or '')
        route = parts.path
        if not target or canonical_path(route) != route:
            self.send_error(404)
            return
        if not self._authorized(route):
            self._refuse(route)
            return
        cancel = re.fullmatch(r'/api/exports/([a-f0-9]{32})/cancel', route)
        if cancel:
            try:
                self._json(200, self.server.jobs.status(cancel.group(1), cancel=True))
            except KeyError:
                self._json(404, {'error': 'Unknown export'})
            return
        if route not in POST_ROUTES:
            self.send_error(404)
            return
        function, limit, stream = POST_ROUTES[route]
        try:
            try:
                length = int(self.headers.get('Content-Length', '0'))
            except ValueError:
                raise ValueError('Upload size is invalid') from None
            if length <= 0 or length > limit:
                raise ValueError('Upload size is invalid')
            if stream:
                function(self, length, parse_qs(parts.query))
                return
            body = self.rfile.read(length)
            if len(body) != length:
                raise ValueError('Incomplete request')
            function(self, body)
        except (ValueError, KeyError, TypeError) as error:
            self._json(400, {'error': str(error)})
        except Exception as error:
            self._json(500, {'error': str(error)})


class StudioServer(ThreadingHTTPServer):
    # Each request is its own connection, and a page load asks for dozens of files at once.
    # socketserver's default backlog of 5 can overflow then, and Windows refuses the extra
    # connections: the page loads with some of its scripts missing.
    request_queue_size = 128

    # On Windows SO_REUSEADDR lets a second socket bind the same address and port, even from
    # another user account, and connections then go to either one. Splice's desktop port is
    # fixed, so it binds exclusively there: another program on the port makes Splice exit with
    # its message, and nothing can bind beside Splice later. POSIX SO_REUSEADDR only skips
    # TIME_WAIT and never allows two listeners, so it stays on there.
    @property
    def allow_reuse_address(self):
        return os.name != 'nt'

    def server_bind(self):
        if os.name == 'nt':
            self.socket.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
        super().server_bind()

    def __init__(self, *args, launch_token):
        self.jobs = ExportJobs()
        self._proxies = None
        self._proxies_lock = threading.Lock()
        self.closing = False
        # Per-launch secrets. The cookie proves a request comes from a page
        # this server served; the page token proves a fetch was made by it.
        self.session = secrets.token_urlsafe(32)
        self.page_token = secrets.token_urlsafe(32)
        # Proves this server to its page's engine check (/api/ping); never sent by the page.
        self.engine_key = secrets.token_urlsafe(32)
        self.launch_token = launch_token
        self._launch_claimed = False
        self._launch_lock = threading.Lock()
        # Called once the launch link is used (the desktop launcher deletes its launch file).
        self.on_launch = None
        super().__init__(*args)
        self.cookie_name = f'splice_session_{self.server_port}'

    @property
    def proxies(self):
        """The background ingest queue (proxy_jobs.py), made on first use."""
        with self._proxies_lock:
            if self._proxies is None:
                if self.closing:
                    raise ValueError('The server is shutting down')
                from proxy_jobs import ProxyQueue
                self._proxies = ProxyQueue()
            return self._proxies

    def resume_ingest(self):
        """At start: continue proxy jobs a previous run left queued or running."""
        from proxy_jobs import pending_jobs
        if pending_jobs():
            self.proxies

    def cookie(self):
        return f'{self.cookie_name}={self.session}; Path=/; HttpOnly; SameSite=Strict'

    def launch_url(self):
        return f'http://127.0.0.1:{self.server_port}/?launch={self.launch_token}'

    def claim_launch(self, token):
        """The launch link works once, so a copy seen later (shell history,
        a process list, browser history) grants nothing."""
        with self._launch_lock:
            if self._launch_claimed or not hmac.compare_digest(token.encode('utf-8', 'replace'),
                                                               self.launch_token.encode()):
                return False
            self._launch_claimed = True
        if self.on_launch:
            try:
                self.on_launch()
            except Exception as error:  # noqa: BLE001 - the session must still be issued
                # Windows may refuse to delete a launch file the browser still holds open. The
                # link in it is spent now, so the file grants nothing; the launcher removes it
                # again on exit. Never let this cost the user the session.
                print(f'Splice: the launch callback failed after the link was used ({type(error).__name__}: '
                      f'{error}); continuing.', file=sys.stderr, flush=True)
        return True

    def new_launch_url(self):
        """A fresh one-time launch link, for the operator of ``python3 server.py`` whose browser lost
        the session (a browser restart drops the cookie). Only the console and the USR1 signal call
        this: no request can, so the proof of authority is access to the server process itself.
        The previous link stops working; the session itself is unchanged, so open windows stay in."""
        with self._launch_lock:
            self.launch_token = secrets.token_urlsafe(32)
            self._launch_claimed = False
        return self.launch_url()

    def server_close(self):
        with _queue_lock:
            self.closing = True
            queue = getattr(self, 'render_queue', None)
        if queue is not None:
            queue.shutdown()
        with self._proxies_lock:
            proxies = self._proxies
        if proxies is not None:
            proxies.shutdown()
        self.jobs.shutdown()
        super().server_close()


def create_server(port=0, launch_token=None):
    """The session cookie is issued only by the one-time launch link,
    ``server.launch_url()``. ``launch_token`` defaults to a fresh secret."""
    return StudioServer(('127.0.0.1', port), Handler, launch_token=launch_token or secrets.token_urlsafe(32))

def _exit_on_terminate(signum, frame):
    raise KeyboardInterrupt


RELAUNCH_HINT = ('Lost the session (a browser restart, another browser)? Press Enter here for a new one-time link'
                 + (', or run kill -USR1 {pid}.' if hasattr(signal, 'SIGUSR1') else '.'))


def print_new_launch(server):
    """Print a fresh one-time link to the operator's console (stdout, like the first one)."""
    print(server.new_launch_url(), flush=True)
    print('That is a new one-time link; the earlier one no longer works.', file=sys.stderr, flush=True)


def _in_foreground(fd):
    """False only when this process is a background job of ``fd``'s terminal, the one case where
    reading it would stop the process. True otherwise: the foreground job, a terminal that is not
    this process's controlling terminal (tcgetpgrp fails; job control does not apply to it), a
    terminal gone away (the read then ends the reader), or a platform without job control."""
    if not hasattr(os, 'tcgetpgrp'):
        return True
    try:
        return os.tcgetpgrp(fd) == os.getpgrp()
    except OSError:
        return True


BACKGROUND_POLL_SECONDS = 1.0


def offer_relaunch(server, console=None, poll=BACKGROUND_POLL_SECONDS):
    """Let the operator ask for a new launch link: Enter on the server's own terminal (when its
    input is a terminal) or SIGUSR1 where the platform has it. Both need local access to this
    process as its user; nothing a web page or another local user can send reaches either.

    The console is read only while this process is the terminal's foreground job. ``python3
    server.py &`` must keep serving: a background job that reads its terminal is stopped by the
    kernel (SIGTTIN), so that signal is ignored here (the read then fails with EIO instead) and a
    background job checks once every ``poll`` seconds whether ``fg`` has brought it forward."""
    console = console if console is not None else sys.stdin
    main = threading.current_thread() is threading.main_thread()
    if hasattr(signal, 'SIGUSR1') and main:
        signal.signal(signal.SIGUSR1, lambda signum, frame: print_new_launch(server))
    try:
        fd = console.fileno()
        interactive = console.isatty()
    except (AttributeError, OSError, ValueError):  # no stdin at all (pythonw), or a closed one
        fd, interactive = None, False
    if not interactive:
        return False
    if hasattr(signal, 'SIGTTIN'):
        if not main:
            return False  # Only the main thread can ignore SIGTTIN; without that a read could stop the server.
        signal.signal(signal.SIGTTIN, signal.SIG_IGN)
    stop = threading.Event()

    def read():
        while not stop.is_set():
            if not _in_foreground(fd):
                stop.wait(poll)  # a background job: wait for fg, never read
                continue
            try:
                line = console.readline()
            except (OSError, ValueError):
                # EIO: moved to the background mid-read (Ctrl-Z, bg) or the terminal hung up.
                if not _in_foreground(fd):
                    continue
                return  # the terminal went away; the signal still works
            if not line:
                return  # end of input (Ctrl-D)
            print_new_launch(server)
    threading.Thread(target=read, daemon=True, name='splice-relaunch-console').start()
    return True

if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--port', type=int, default=8765)
    parser.add_argument('--exit-with-stdin', action='store_true',
                        help='Stop the server when the desktop launcher closes its input pipe. A line '
                             '"relaunch" on that pipe prints a new one-time launch link on stdout.')
    parser.add_argument('--require-ffmpeg-features', action='store_true',
                        help='Refuse to start, with a message, if FFmpeg lacks a filter or codec Splice needs.')
    args = parser.parse_args()
    # Nothing this server starts outlives it, however it ends (kill -9 and TerminateProcess
    # included): splice_platform's helpers give each child PR_SET_PDEATHSIG on Linux, and on
    # Windows this job object kills every process still in it when the server's last handle closes.
    # macOS has neither; there the workers' own watch threads and broken pipes stop them.
    import splice_platform
    splice_platform.kill_tree_on_exit()
    if args.require_ffmpeg_features:
        import runtime_check
        problem = runtime_check.startup_problem()
        if problem:
            print(problem, file=sys.stderr, flush=True)
            sys.exit(3)
    try:
        server = create_server(args.port)
    except OSError as error:
        print(f'Splice could not listen on 127.0.0.1:{args.port} ({error.strerror or error}). '
              'Close the program using that port, or the other Splice window, and try again.', file=sys.stderr, flush=True)
        sys.exit(4)
    resolve_http.clean_staging_at_start()
    server.resume_ingest()
    with server:
        signal.signal(signal.SIGTERM,_exit_on_terminate)
        if args.exit_with_stdin:
            # Watch the launcher pipe without exposing it as the standard
            # input of child processes created by the render server.
            parent_pipe = os.dup(sys.stdin.fileno())
            with open(os.devnull, "rb") as null:
                os.dup2(null.fileno(), sys.stdin.fileno())
            if os.name == "nt":
                import ctypes
                import msvcrt
                ctypes.windll.kernel32.SetStdHandle(-10, ctypes.c_void_p(msvcrt.get_osfhandle(sys.stdin.fileno())))

            def stop_on_parent_exit():
                # Only the launcher holds this pipe. "relaunch": its window lost its page (a
                # renderer crash), so it needs a new one-time link; the server keeps running.
                with os.fdopen(parent_pipe, "rb") as pipe:
                    for line in pipe:
                        if line.strip() == b"relaunch":
                            print(server.new_launch_url(), flush=True)
                server.shutdown()

            threading.Thread(target=stop_on_parent_exit, daemon=True).start()
            # The launcher reads the one-time launch link from the first line.
            print(server.launch_url(), flush=True)
        else:
            # The first stdout line is the one-time launch link (tests read it).
            print(server.launch_url(), flush=True)
            print('Open the link above in your browser to start Splice. It works once. '
                  f'http://127.0.0.1:{server.server_port}/ alone is refused.', file=sys.stderr, flush=True)
            offer_relaunch(server)
            print(RELAUNCH_HINT.format(pid=os.getpid()), file=sys.stderr, flush=True)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass
