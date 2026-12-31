"""The session cookie alone authorizes nothing (browsers send it to every server on 127.0.0.1):
every API route needs the page secret, media elements need a signed URL, and the secret is only
in the one-time launch link's response."""
import http.client
import json
import os
from pathlib import Path
import re
import shutil
import sys
import tempfile
import time
import unittest
from urllib.parse import quote

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / 'tests'))

import server  # noqa: E402
from server import media_signature, sign_media_url  # noqa: E402
from test_media_server import ServerProcess  # noqa: E402

REFUSED = 'Splice refused a request that did not come from its own window.'
JOB = 'e' * 32


def every_route():
    """(method, path) for every route the server answers: the tables, plus the export job routes."""
    routes = [('GET', path) for path in server.GET_ROUTES] + [('POST', path) for path in server.POST_ROUTES]
    routes += [('GET', f'/api/exports/{JOB}'), ('GET', f'/api/exports/{JOB}/file'), ('GET', f'/api/exports/{JOB}/preview'),
               ('HEAD', f'/api/exports/{JOB}/file'), ('POST', f'/api/exports/{JOB}/cancel')]
    return routes


class RouteTable(unittest.TestCase):
    def test_the_table_is_every_decorated_route(self):
        source = (ROOT / 'server.py').read_text(encoding='utf-8')
        decorated = re.findall(r"^@(get|post)\('([^']+)'", source, re.M)
        self.assertEqual(sorted(path for _, path in decorated), sorted([*server.GET_ROUTES, *server.POST_ROUTES]))
        self.assertGreater(len(decorated), 45)


class CookieAlone(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temp = tempfile.TemporaryDirectory(prefix='splice-auth-')
        cls.data = Path(cls.temp.name) / 'data'
        cls.server = ServerProcess(cls.data)
        clip = Path(cls.temp.name) / 'clip.mp4'
        shutil.copy(ROOT / 'assets' / 'ridge.mp4', clip)
        status, data = cls.server.json('POST', '/api/media/link', {'paths': [str(clip)]})
        assert status == 200, data
        cls.clip, cls.src = clip, data['files'][0]['src']

    @classmethod
    def tearDownClass(cls):
        cls.server.close()
        cls.temp.cleanup()

    def send(self, method, path, headers=None, body=None):
        connection = http.client.HTTPConnection('127.0.0.1', self.server.port, timeout=30)
        try:
            sent = {'Host': f'127.0.0.1:{self.server.port}', **(headers or {})}
            if method == 'POST':
                body = body if body is not None else b'{}'
                sent.setdefault('Content-Type', 'application/json')
            connection.request(method, path, body=body, headers=sent)
            response = connection.getresponse()
            return response.status, response.read()
        finally:
            connection.close()

    def cookie(self, **extra):
        return {'Cookie': self.server.cookie, 'Sec-Fetch-Site': 'same-origin', **extra}

    def test_every_api_route_refuses_the_cookie_alone(self):
        routes = every_route()
        for method, path in routes:
            for label, headers in (('cookie only', self.cookie()),
                                   ('cookie and a browser navigation', self.cookie(**{'Sec-Fetch-Site': 'none'})),
                                   ('cookie, no Sec-Fetch headers', {'Cookie': self.server.cookie}),
                                   ('cookie and a wrong secret', self.cookie(**{server.TOKEN_HEADER: 'x' * 43})),
                                   ('cookie and a forged signature', self.cookie())):
                target = path
                if label == 'cookie and a forged signature':
                    target = path + ('&' if '?' in path else '?') + f'splice-exp={int(time.time()) + 60}&splice-sig={"A" * 43}'
                with self.subTest(route=f'{method} {path}', request=label):
                    status, body = self.send(method, target, headers)
                    self.assertEqual(status, 403, body[:200])
                    if method != 'HEAD':
                        self.assertEqual(json.loads(body)['error'], REFUSED)
        # Not vacuous: the same routes do answer the page's own requests.
        status, body = self.send('GET', '/api/ingest/settings', self.cookie(**{server.TOKEN_HEADER: self.server.token}))
        self.assertEqual(status, 200, body)
        status, _ = self.send('GET', f'/api/exports/{JOB}', self.cookie(**{server.TOKEN_HEADER: self.server.token}))
        self.assertEqual(status, 404)
        self.assertGreater(len(routes), 50)

    def test_media_refuses_the_cookie_alone(self):
        for method in ('GET', 'HEAD'):
            for path in (self.src, f'/media/{"d" * 32}/x.mp4'):
                status, _ = self.send(method, path, self.cookie(**{'Sec-Fetch-Dest': 'video', 'Range': 'bytes=0-9'}))
                self.assertEqual(status, 403, (method, path))
        status, data = self.send('GET', self.src, self.cookie(**{server.TOKEN_HEADER: self.server.token}))
        self.assertEqual((status, data), (200, self.clip.read_bytes()))

    def test_the_cookie_alone_gets_only_the_static_shell(self):
        for headers in (self.cookie(), {'Cookie': self.server.cookie}, self.cookie(**{'Sec-Fetch-Site': 'none'})):
            status, page = self.send('GET', '/', headers)
            self.assertEqual(status, 200)
            self.assertEqual(page, (ROOT / 'index.html').read_bytes())
            self.assertNotIn(self.server.token.encode(), page)
        # The launch link that handed out the secret is spent.
        status, page = self.send('GET', '/?launch=' + 'z' * 43, {'Sec-Fetch-Site': 'none'})
        self.assertEqual(status, 403)
        self.assertNotIn(self.server.token.encode(), page)

    def test_signed_media_urls(self):
        element = self.cookie(**{'Sec-Fetch-Dest': 'video', 'Range': 'bytes=0-99'})
        signed = sign_media_url(self.server.token, self.src)
        status, data = self.send('GET', signed, element)
        self.assertEqual((status, data), (206, self.clip.read_bytes()[:100]))
        self.assertEqual(self.send('HEAD', signed, element)[0], 206)
        now = int(time.time())
        expired = now - 5
        cases = {
            'no cookie': (signed, {'Range': 'bytes=0-99'}),
            'expired': (f'{self.src}?splice-exp={expired}&splice-sig={media_signature(self.server.token, self.src, expired)}', element),
            'expiry beyond the limit': (sign_media_url(self.server.token, self.src, ttl=server.MEDIA_URL_TTL + 3600), element),
            'tampered signature': (signed[:-2] + ('AA' if not signed.endswith('AA') else 'BB'), element),
            'tampered expiry': (signed.replace(f'splice-exp={signed.split("splice-exp=")[1].split("&")[0]}',
                                               f'splice-exp={now + 600}'), element),
            'signature of another path': (f'/media/{"d" * 32}/x.mp4?' + signed.split('?', 1)[1], element),
            'another session\'s secret': (sign_media_url('another-launch-secret-' + 'q' * 20, self.src), element),
            'signature only, no expiry': (self.src + '?splice-sig=' + signed.split('splice-sig=')[1], element),
            'another local origin': (signed, {**element, 'Origin': 'http://127.0.0.1:1'}),
            'same-site fetch from another port': (signed, {**element, 'Sec-Fetch-Site': 'same-site'}),
            'another host name': (signed, {**element, 'Host': f'localhost:{self.server.port}'}),
        }
        for label, (url, headers) in cases.items():
            with self.subTest(label):
                self.assertEqual(self.send('GET', url, headers)[0], 403)
        # A signature never opens an API route that is not an element route.
        signed_api = sign_media_url(self.server.token, '/api/files?path=' + quote('/'))
        self.assertEqual(self.send('GET', signed_api, self.cookie())[0], 403)
        # The export file and preview routes take a signature (an unknown job then answers 404).
        for suffix in ('file', 'preview'):
            self.assertEqual(self.send('GET', sign_media_url(self.server.token, f'/api/exports/{JOB}/{suffix}'), self.cookie())[0], 404)

    def test_signatures_are_scrubbed_from_the_log(self):
        signed = sign_media_url(self.server.token, self.src)
        self.send('GET', signed, self.cookie())
        signature = signed.split('splice-sig=')[1]
        time.sleep(.2)
        self.assertNotIn(signature, self.server.logs())
        self.assertIn('splice-sig=…', self.server.logs())

    def test_another_local_origin_cannot_use_the_cookie(self):
        # What a page or server on another 127.0.0.1 port can send along with the leaked cookie.
        secret = {server.TOKEN_HEADER: self.server.token}
        for label, headers in (('Origin of another port', self.cookie(Origin='http://127.0.0.1:1', **secret)),
                               ('Origin localhost', self.cookie(Origin=f'http://localhost:{self.server.port}', **secret)),
                               ('Sec-Fetch-Site same-site', self.cookie(**{'Sec-Fetch-Site': 'same-site'}, **secret)),
                               ('Sec-Fetch-Site cross-site', self.cookie(**{'Sec-Fetch-Site': 'cross-site'}, **secret)),
                               ('DNS rebinding host', {**self.cookie(**secret), 'Host': f'attacker.example:{self.server.port}'})):
            with self.subTest(label):
                self.assertEqual(self.send('GET', '/api/files?path=' + quote(str(Path.home())), headers)[0], 403)
                self.assertEqual(self.send('POST', '/api/media/cache/delete', headers,
                                           json.dumps({'ids': ['0' * 32], 'confirm': True}).encode())[0], 403)

    def test_static_files_are_only_the_apps_own(self):
        for path in ('/splice-auth.js', '/ingest.js', '/studio.css', '/assets/ridge.mp4', '/assets/fonts/fonts.css'):
            self.assertEqual(self.send('GET', path)[0], 200, path)
        for path in ('/node_modules/playwright-core/package.json', '/tests/splice-server.cjs', '/docs/editing.md',
                     '/desktop/windows/main.cjs', '/vendor/py_premiere/__init__.py', '/server.py', '/.git/config',
                     '/interchange/api.py'):
            self.assertEqual(self.send('GET', path)[0], 404, path)
        # Files that do exist, with names the extension filter allows, in folders outside the app's
        # own: a page or script there would run as this origin. Planted for the test, so the
        # folder allowlist (not a missing file or the extension) is what refuses them.
        planted = []
        for folder in (ROOT / 'node_modules' / f'splice-test-{os.getpid()}', ROOT / 'docs' / f'splice-test-{os.getpid()}',
                       ROOT / 'tests' / f'splice-test-{os.getpid()}'):
            folder.mkdir(parents=True, exist_ok=True)
            self.addCleanup(shutil.rmtree, folder, True)
            for name in ('evil.html', 'evil.js', 'evil.svg', 'evil.css'):
                (folder / name).write_text('<script>parent.postMessage(sessionStorage.getItem("splice-session"),"*")</script>')
                planted.append('/' + (folder / name).relative_to(ROOT).as_posix())
        for path in planted:
            with self.subTest(path):
                self.assertEqual(self.send('GET', path, self.cookie())[0], 404, path)
                self.assertEqual(self.send('GET', path, self.cookie(**{server.TOKEN_HEADER: self.server.token}))[0], 404, path)
        # Never an HTML page from the static branch, even in the app's own folders: the only page
        # is the app's (served at / and /index.html, with its checks).
        for page in (ROOT / f'splice-test-{os.getpid()}.html', ROOT / 'assets' / f'splice-test-{os.getpid()}.html'):
            page.write_text('<script>parent.postMessage(sessionStorage.getItem("splice-session"),"*")</script>')
            self.addCleanup(page.unlink, True)
            with self.subTest(page.name):
                self.assertEqual(self.send('GET', '/' + page.relative_to(ROOT).as_posix(), self.cookie())[0], 404)

    # Spellings of the app page and of a static file that are not their canonical path. Each must be
    # refused (404) or, for the app page, never answer with the app page outside _serve_app.
    PAGE_ALIASES = ('/%2Findex.html', '/%2F%2Findex.html', '/%2findex.html', '//index.html', '/index.html/',
                    '/./index.html', '/assets/../index.html', '/assets/%2e%2e/index.html', '/%2e/index.html',
                    '/assets%2F..%2Findex.html', '/INDEX.HTML', '/Index.html', '/index.HTML', '/index.html%2F',
                    '/index.html/.', '/assets/..%2Findex.html', '/%5Cindex.html', '/assets%5C..%5Cindex.html',
                    '/index.html%00', '/.%2Findex.html', '/index.html;', '/assets/fonts/../../index.html',
                    # Spellings that decode or parse to the app page's path: percent-encoded, after
                    # '//' (a "host"), or an empty host.
                    '///index.html', '/%69ndex.html', '/index%2Ehtml', '//x/', '//x/index.html',
                    '//127.0.0.1/index.html', '//127.0.0.1/')
    FILE_ALIASES = ('/%2Fsplice-auth.js', '//splice-auth.js', '/splice-auth.js/', '/./splice-auth.js',
                    '/assets/../splice-auth.js', '/assets/%2E%2E/splice-auth.js', '/SPLICE-AUTH.JS', '/Splice-auth.js',
                    '/assets/fonts/../../studio.css', '/assets//ridge.mp4', '/assets/./ridge.mp4', '/assets/RIDGE.mp4',
                    '/assets%2Fridge.mp4', '/assets%5Cridge.mp4', '/assets/ridge.mp4/', '/Assets/ridge.mp4',
                    '//127.0.0.1/splice-auth.js', '///splice-auth.js', '//x/assets/ridge.mp4')

    def test_no_alias_of_the_app_page_or_a_static_file(self):
        app = (ROOT / 'index.html').read_bytes()
        secret = {server.TOKEN_HEADER: self.server.token}
        for path in self.PAGE_ALIASES:
            for label, headers in (('cookie', self.cookie()), ('cookie and secret', self.cookie(**secret)), ('nothing', {})):
                with self.subTest(path=path, request=label):
                    status, body = self.send('GET', path, headers)
                    self.assertEqual(status, 404, (path, body[:120]))
                    self.assertNotIn(b'splice-auth.js', body)
                    self.assertNotEqual(body, app)
        for path in self.FILE_ALIASES:
            with self.subTest(path=path):
                self.assertEqual(self.send('GET', path, self.cookie())[0], 404, path)
        # Absolute form (what a client sends to a proxy) is refused for every path and method.
        for host in (f'127.0.0.1:{self.server.port}', 'evil.example'):
            for path in ('/', '/index.html', '/splice-auth.js', '/api/ingest/settings'):
                with self.subTest(absolute=host + path):
                    self.assertEqual(self.send('GET', f'http://{host}{path}', self.cookie(**secret))[0], 404)
            with self.subTest(absolute_post=host):
                self.assertEqual(self.send('POST', f'http://{host}/api/ingest/settings', self.cookie(**secret),
                                           b'{"concurrency": 1}')[0], 404)
        # Not vacuous: the canonical spellings work.
        self.assertEqual(self.send('GET', '/index.html', self.cookie()), (200, app))
        for path in ('/splice-auth.js', '/assets/ridge.mp4', '/studio.css'):
            self.assertEqual(self.send('GET', path, self.cookie())[0], 200, path)
        # API and media paths are canonical too, and a non-canonical one is refused before any route.
        for path in ('/api//ingest/settings', '/api/ingest/settings/', '/api/./ingest/settings', '/api%2Fingest/settings',
                     self.src + '/', self.src.replace('/media/', '/media//'), self.src.replace('/linked/', '/linked/./')):
            with self.subTest(path=path):
                self.assertEqual(self.send('GET', path, self.cookie(**secret))[0], 404, path)
        for path in ('/api//ingest/settings', '/api/ingest/settings/', '/api/./ingest/settings', '/api%2Fingest/settings'):
            with self.subTest(post=path):
                self.assertEqual(self.send('POST', path, self.cookie(**secret), b'{"concurrency": 1}')[0], 404, path)
        self.assertEqual(self.send('GET', '/api/ingest/settings', self.cookie(**secret))[0], 200)

    def test_unparsable_request_lines_get_headers_too(self):
        """http.server answers a request line it cannot parse before routing; that reply is a full
        HTTP/1.0 response with the security headers, never a bare HTTP/0.9 body."""
        import socket
        for line in (b'GET / HTTP/2.0', b'GET / HTTP/1.1 x', b'GET / HTTP/x.y', b'GET /', b'BREW /'):
            with self.subTest(line=line):
                with socket.create_connection(('127.0.0.1', self.server.port), timeout=10) as connection:
                    connection.sendall(line + b'\r\n\r\n')
                    reply = b''
                    while chunk := connection.recv(65536):
                        reply += chunk
                head = reply.split(b'\r\n\r\n', 1)[0].decode('latin-1')
                self.assertRegex(head, r'^HTTP/1\.[01] [45]\d\d ', line)
                self.assertIn('X-Frame-Options: DENY', head, line)
                self.assertIn("frame-ancestors 'none'", head, line)
                self.assertIn('X-Content-Type-Options: nosniff', head, line)

    def assert_protected(self, headers, what):
        self.assertEqual(headers.get('x-frame-options'), 'DENY', what)
        policy = headers.get('content-security-policy', '')
        self.assertIn("frame-ancestors 'none'", policy, what)
        self.assertEqual(headers.get('referrer-policy'), 'no-referrer', what)
        self.assertEqual(headers.get('x-content-type-options'), 'nosniff', what)
        return policy

    def test_every_response_refuses_framing(self):
        secret = {server.TOKEN_HEADER: self.server.token}
        requests = [
            ('GET', '/', self.cookie()), ('GET', '/index.html', self.cookie()), ('HEAD', '/', self.cookie()),
            ('GET', '/', {}),  # 403 page
            ('GET', '/?launch=' + 'z' * 43, {'Sec-Fetch-Site': 'none'}),
            ('GET', '/splice-auth.js', {}), ('GET', '/studio.css', {}), ('GET', '/assets/ridge.mp4', {}),
            ('GET', '/assets/icon.svg', {}), ('GET', '/assets/ridge.mp4', {'Range': 'bytes=0-9'}),
            ('GET', '/assets/ridge.mp4', {'Range': 'bytes=99999999-'}),  # 416
            ('GET', '/missing.js', {}), ('GET', '/%2Findex.html', self.cookie()), ('GET', '/index.html/', self.cookie()),
            ('GET', '/api/ingest/settings', self.cookie(**secret)), ('GET', '/api/ingest/settings', self.cookie()),
            ('GET', '/api/nothing-here', self.cookie(**secret)),
            ('GET', self.src, self.cookie(**secret)), ('HEAD', self.src, self.cookie(**secret)), ('GET', self.src, self.cookie()),
            ('GET', f'/api/exports/{JOB}', self.cookie(**secret)),
            ('POST', '/api/ingest/settings', self.cookie(**secret)), ('POST', '/api/ingest/settings', self.cookie()),
            ('POST', '/api/no-such-route', self.cookie(**secret)),
            ('PUT', '/', self.cookie()), ('DELETE', '/api/ingest/settings', self.cookie(**secret)), ('OPTIONS', '/', {}),
            ('GET', '/', {'Host': 'attacker.example'}),
        ]
        for method, path, headers in requests:
            with self.subTest(method=method, path=path, headers=sorted(headers)):
                connection = http.client.HTTPConnection('127.0.0.1', self.server.port, timeout=30)
                try:
                    sent = {'Host': f'127.0.0.1:{self.server.port}', **headers}
                    connection.request(method, path, body=b'{}' if method == 'POST' else None, headers=sent)
                    response = connection.getresponse()
                    response.read()
                    got = {k.lower(): v for k, v in response.getheaders()}
                finally:
                    connection.close()
                policy = self.assert_protected(got, (method, path, response.status))
                self.assertEqual(len(response.headers.get_all('X-Frame-Options')), 1, 'one header, not duplicates')
                self.assertIn("default-src 'self'", policy)
                self.assertIn("script-src 'self'", policy)
                self.assertNotIn('unsafe-eval', policy)
                self.assertNotIn("script-src 'self' 'unsafe-inline'", policy)

    def test_the_engine_proves_itself_with_a_key_the_page_never_sends(self):
        launch = server.launch_page('S' * 43, 'n0nce', 'K' * 43)
        self.assertIn(b'"engineKey": "' + b'K' * 43 + b'"', launch)
        import base64, hashlib, hmac as _hmac
        expected = base64.urlsafe_b64encode(_hmac.new(b'K' * 43, b'splice-ping\nabcdefghijklmnop', hashlib.sha256).digest()).rstrip(b'=').decode()
        self.assertEqual(server.engine_proof('K' * 43, 'abcdefghijklmnop'), expected)
        self.assertNotEqual(server.engine_proof('S' * 43, 'abcdefghijklmnop'), expected, 'the page secret is not the key')
        status = (ROOT / 'engine-status.js').read_text(encoding='utf-8')
        self.assertNotIn('engineKey', status, 'the page never sends the engine key')

    def test_the_launch_page_keeps_the_secret_in_session_storage_only(self):
        launch = server.launch_page('S' * 43, 'n0nce')
        self.assertIn(b'sessionStorage.setItem', launch)
        self.assertNotIn(b'localStorage', launch)
        self.assertIn(b'<script nonce="n0nce">', launch)
        policy = server.launch_policy('n0nce')
        self.assertIn("script-src 'nonce-n0nce'", policy)
        self.assertIn("frame-ancestors 'none'", policy)
        auth = (ROOT / 'splice-auth.js').read_text(encoding='utf-8')
        self.assertNotIn("localStorage.getItem", auth)
        self.assertIn("sessionStorage.getItem(KEY)", auth)


class LaunchPage(unittest.TestCase):
    def test_a_fresh_launch_link_answers_with_its_own_script_policy(self):
        temp = tempfile.TemporaryDirectory(prefix='splice-auth-launch-')
        self.addCleanup(temp.cleanup)
        process = ServerProcess(Path(temp.name) / 'data')
        self.addCleanup(process.close)
        self.assertTrue(process.launch_headers['content-security-policy'].startswith("default-src 'none'; script-src 'nonce-"))
        nonce = re.search(r"'nonce-([^']+)'", process.launch_headers['content-security-policy']).group(1)
        self.assertIn(f'<script nonce="{nonce}">'.encode(), process.launch_body)
        self.assertEqual(process.launch_headers['x-frame-options'], 'DENY')
        self.assertNotIn(b'localStorage', process.launch_body)


class ConstantTimeCompares(unittest.TestCase):
    """Every comparison of a secret (page secret, media signature, session cookie, launch token) is
    hmac.compare_digest. A timing difference cannot be seen by a functional test, so read the code."""
    # function -> the names in it that hold a secret or a value compared with one
    CHECKED = {'_page_secret': {'token', 'page_token'}, '_signed': {'signature', 'expected'},
               '_session': {'value', 'expected', 'session'}, 'claim_launch': {'token', 'launch_token'}}

    def test_every_secret_is_compared_in_constant_time(self):
        import ast
        tree = ast.parse((ROOT / 'server.py').read_text(encoding='utf-8'))
        functions = {node.name: node for node in ast.walk(tree) if isinstance(node, ast.FunctionDef)}
        for name, secrets in self.CHECKED.items():
            with self.subTest(name):
                function = functions[name]
                calls = [node for node in ast.walk(function) if isinstance(node, ast.Call)
                         and ast.unparse(node.func) == 'hmac.compare_digest']
                self.assertTrue(calls, f'{name} compares its secret without hmac.compare_digest')
                for node in ast.walk(function):
                    if isinstance(node, ast.Compare) and any(isinstance(op, (ast.Eq, ast.NotEq, ast.In, ast.NotIn, ast.Is))
                                                             for op in node.ops):
                        names = {n.id for n in ast.walk(node) if isinstance(n, ast.Name)} | \
                                {n.attr for n in ast.walk(node) if isinstance(n, ast.Attribute)}
                        self.assertFalse(names & secrets, f'{name}: a secret compared with ==/in: {ast.unparse(node)}')


class Signature(unittest.TestCase):
    """splice-auth.js signs in the page exactly as the server verifies (a known vector)."""

    def test_vector(self):
        self.assertEqual(media_signature('key', '/media/linked/' + 'a' * 32 + '/A%20B.mov', 1700000000),
                         SIGNATURE_VECTOR)


# HMAC-SHA256(key='key', '/media/linked/aaa…/A%20B.mov\n1700000000'), base64url without padding;
# tests/auth-flow.cjs checks the page's SpliceAuth.signature() against the same value.
SIGNATURE_VECTOR = '0ynaN_XYp18hyy_ycdvuLAs32PS41GXLgps9PwqVELg'


if __name__ == '__main__':
    unittest.main()
