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
                     '/tests/fixtures/x.html', '/interchange/api.py', '/artifacts/x.html'):
            self.assertEqual(self.send('GET', path)[0], 404, path)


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
