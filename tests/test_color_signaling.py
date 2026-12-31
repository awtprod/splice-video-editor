"""Colour signalling of every delivery, found validating clip effects:

- a ProRes export of a fully Rec. 601-tagged source failed: prores_metadata takes only a few
  transfer codes, and refused SMPTE 170M (as it does SDR Rec. 2020's), while FFmpeg's own
  -color_trc option refused the BT.470 BG (PAL) transfer in every encoder;
- an image sequence of a fully Rec. 601-tagged source keeps its colour (it is read with its own
  matrix, not Rec. 709's);
- an HDR (PQ, HLG) source tone-maps to SDR in every delivery that cannot carry HDR: a DPX or a
  10-bit H.264 kept the PQ or HLG code values under Rec. 709 tags, and the DPX header said
  "linear" for whatever the frames held.
"""
import array
import json
import subprocess
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import delivery  # noqa: E402
import render_movie  # noqa: E402
from renderer_under_test import render_to_file  # noqa: E402
from test_effects_regressions import Fixture  # noqa: E402
from test_effects import ffmpeg  # noqa: E402

W, H, FPS = 256, 144, 25   # DNxHR needs at least 256 × 120
GRADIENT = (f"nullsrc=s={W}x{H}:r={FPS}:d=0.2,format=gbrp16le,"
            "geq=r='3000+56000*X/W':g='60000-54000*Y/H':b='8000+50000*(X+Y)/(W+H)'")


def tagged(matrix, primaries, transfer, zscale_matrix, pixel_format, codec=('-c:v', 'libx264', '-qp', '0')):
    """Source arguments: the gradient in ``pixel_format`` with its stream and frames tagged
    (setparams: FFmpeg 8 lets the frame tags win over -colorspace and friends)."""
    return ['-f', 'lavfi', '-i', GRADIENT, '-vf', f'zscale=m={zscale_matrix}:r=limited:dither=none,format={pixel_format},'
            f'setparams=colorspace={matrix}:color_primaries={primaries}:color_trc={transfer}:range=tv', *codec,
            *(['-pix_fmt', pixel_format] if 'libx264' in codec else [])]


SOURCES = {
    'bt601-8.mp4': tagged('smpte170m', 'smpte170m', 'smpte170m', '170m', 'yuv444p'),
    'bt601-10.mp4': tagged('smpte170m', 'smpte170m', 'smpte170m', '170m', 'yuv444p10le'),
    'pal.mp4': tagged('bt470bg', 'bt470bg', 'bt470bg', '470bg', 'yuv444p10le'),
    'sdr2020.mp4': tagged('bt2020nc', 'bt2020', 'bt2020-10', '2020_ncl', 'yuv444p10le'),
    'p3.mp4': tagged('bt709', 'smpte432', 'iec61966-2-1', '709', 'yuv444p10le'),
    'pq.mov': tagged('bt2020nc', 'bt2020', 'smpte2084', '2020_ncl', 'yuv444p10le', ('-c:v', 'prores_ks', '-profile:v', '4')),
    'hlg.mov': tagged('bt2020nc', 'bt2020', 'arib-std-b67', '2020_ncl', 'yuv444p10le', ('-c:v', 'prores_ks', '-profile:v', '4')),
}
ZSCALE_MATRIX = {'bt709': '709', 'smpte170m': '170m', 'bt470bg': '470bg', 'bt2020nc': '2020_ncl'}


def stream_tags(path):
    data = json.loads(subprocess.run(['ffprobe', '-v', 'error', '-select_streams', 'v:0', '-show_entries',
                                      'stream=color_primaries,color_transfer,color_space', '-of', 'json', str(path)],
                                     capture_output=True, text=True, check=True, timeout=60).stdout)['streams'][0]
    return data.get('color_primaries'), data.get('color_transfer'), data.get('color_space')


def frame_tags(path):
    """What the first frame says (for ProRes: its frame header), from showinfo."""
    log = subprocess.run(['ffmpeg', '-nostdin', '-hide_banner', '-v', 'info', '-i', str(path), '-frames:v', '1', '-vf', 'showinfo',
                          '-f', 'null', '-'], capture_output=True, text=True, timeout=60).stderr
    found = dict(item.split(':', 1) for item in log.split('color_range:', 1)[1].split('\n', 1)[0].split()[1:])
    return found['color_primaries'], found['color_trc'], found['color_space']


def rgb48(path, matrix=None, frame=2):
    """One frame as 16-bit R'G'B': an image (sequence folder), or a video read with ``matrix``."""
    if path.is_dir():
        path = sorted(p for p in path.iterdir() if p.suffix in ('.tif', '.png', '.dpx', '.exr'))[frame]
        select = 'format=rgb48le'
    else:
        select = f'select=eq(n\\,{frame}),zscale=min={ZSCALE_MATRIX[matrix]}:rin=limited:dither=none,format=rgb48le'
    raw = subprocess.run(['ffmpeg', '-nostdin', '-v', 'error', '-i', str(path), '-vf', select, '-frames:v', '1', '-f', 'rawvideo', '-'],
                         capture_output=True, check=True, timeout=120).stdout
    return array.array('H', raw)


def difference(a, b):
    """(max, mean) |a-b| in 8-bit codes."""
    d = [abs(x-y)/257 for x, y in zip(a, b)]
    return max(d), sum(d)/len(d)


def block_difference(a, b, size=8):
    """Largest difference of an 8 x 8 block's mean colour, in 8-bit codes: the colour, without a
    codec's pixel noise (a wrong matrix moves it by about 32 codes)."""
    worst = 0
    for y0 in range(0, H, size):
        for x0 in range(0, W, size):
            for c in range(3):
                index = [((y*W)+x)*3+c for y in range(y0, y0+size) for x in range(x0, x0+size)]
                worst = max(worst, abs(sum(a[i] for i in index)-sum(b[i] for i in index))/len(index)/257)
    return worst


def clip(media):
    return {'id': 'c', 'type': 'video', 'mediaId': media, 'track': 1, 'start': 0, 'duration': .2, 'in': 0, 'embeddedAudio': False,
            'transition': 'none'}


class ColorSignaling(Fixture):
    @classmethod
    def setUpClass(cls):
        super().setUpClass()
        for name, arguments in SOURCES.items():
            ffmpeg(*arguments, cls.media/name)
        cls.items = [{'id': name, 'name': name, 'src': f'/media/{name}', 'type': 'video', 'duration': .2} for name in SOURCES]

    def render(self, media, name, options):
        images = delivery.VIDEO_CODECS[options['codec']]['kind'] == 'images'
        suffix = '' if images else {'h264': '.mp4', 'hevc': '.mp4', 'av1': '.mp4', 'dnxhr': '.mxf'}.get(options['codec'], '.mov')
        out = self.out(name+suffix)
        render_to_file({'name': 't', 'width': W, 'height': H, 'fps': FPS, 'media': self.items, 'clips': [clip(media)]}, out,
                       options=dict(options))
        return out

    def test_the_sources_are_tagged_as_named(self):
        expected = {'bt601-8.mp4': ('smpte170m', 'smpte170m', 'smpte170m'), 'pal.mp4': ('bt470bg', 'bt470bg', 'bt470bg'),
                    'sdr2020.mp4': ('bt2020', 'bt2020-10', 'bt2020nc'), 'p3.mp4': ('smpte432', 'iec61966-2-1', 'bt709')}
        for name, tags in expected.items():
            with self.subTest(source=name):
                self.assertEqual(stream_tags(self.media/name), tags)
                self.assertEqual(frame_tags(self.media/name), tags)

    def test_a_rec601_source_exports_to_every_prores_profile_in_its_own_colour(self):
        deliveries = {profile: {'codec': 'prores', 'profile': profile} for profile in delivery.PRORES_PROFILES}
        deliveries['4444 alpha'] = {'codec': 'prores', 'profile': '4444', 'alpha': True}
        deliveries['4444xq alpha'] = {'codec': 'prores', 'profile': '4444xq', 'alpha': True}
        for source in ('bt601-8.mp4', 'bt601-10.mp4'):
            reference = rgb48(self.media/source, 'smpte170m')
            for label, options in deliveries.items():
                with self.subTest(source=source, delivery=label):
                    out = self.render(source, f'{source}-{label.replace(" ", "-")}', options)
                    self.assertEqual(stream_tags(out), ('smpte170m', 'smpte170m', 'smpte170m'))
                    # The frame header says Rec. 709 for the transfer: the same curve, the code ProRes has.
                    self.assertEqual(frame_tags(out), ('smpte170m', 'bt709', 'smpte170m'))
                    picture = rgb48(out, 'smpte170m')
                    worst, mean = difference(picture, reference)
                    self.assertLessEqual(block_difference(picture, reference), 2, f'{label}: {worst:.2f}/{mean:.3f} codes from the source')
                    # Proxy, LT and 422 compress harder: isolated pixels reach about 3 codes (mean under 0.7).
                    self.assertLessEqual(worst, 2 if label in ('hq', '4444', '4444xq', '4444 alpha', '4444xq alpha') else 3.5,
                                         f'{label}: {worst:.2f}/{mean:.3f} codes from the source')

    def test_a_rec601_source_keeps_its_colour_in_an_image_sequence(self):
        # Read as Rec. 709 (the image-sequence conform's matrix fixed at bt709), it was 32 codes off.
        reference = rgb48(self.media/'bt601-8.mp4', 'smpte170m')
        for codec in ('tiff', 'png', 'dpx'):
            with self.subTest(codec=codec):
                out = self.render('bt601-8.mp4', f'bt601-{codec}', {'codec': codec, **({'profile': '16'} if codec == 'png' else {})})
                worst, mean = difference(rgb48(out), reference)
                self.assertLessEqual(worst, 2, f'{codec}: {worst:.2f}/{mean:.3f} codes from the source')

    def test_other_sdr_colour_spaces_export_to_every_encoder(self):
        deliveries = {'ProRes 422 HQ': {'codec': 'prores', 'profile': 'hq'}, 'ProRes 4444': {'codec': 'prores', 'profile': '4444'},
                      'DNxHR HQX': {'codec': 'dnxhr', 'profile': 'hqx'},
                      'H.264': {'codec': 'h264', 'rateControl': 'crf', 'crf': 4},
                      'HEVC Main 10': {'codec': 'hevc', 'profile': 'main10', 'rateControl': 'crf', 'crf': 4},
                      'TIFF': {'codec': 'tiff'}, 'DPX': {'codec': 'dpx'}, 'OpenEXR': {'codec': 'exr'}}
        if not delivery.unavailable_reason({'codec': 'av1'}):
            deliveries['AV1'] = {'codec': 'av1', 'profile': 'main10', 'rateControl': 'crf', 'crf': 20, 'speed': '10'}
        sources = {'pal.mp4': ('bt470bg', 'bt470bg', 'bt470bg'), 'sdr2020.mp4': ('bt2020', 'bt2020-10', 'bt2020nc'),
                   'p3.mp4': ('smpte432', 'iec61966-2-1', 'bt709')}
        for source, tags in sources.items():
            reference = rgb48(self.media/source, tags[2])
            for label, options in deliveries.items():
                with self.subTest(source=source, delivery=label):
                    out = self.render(source, f'{source}-{label.replace(" ", "-")}', options)
                    images = out.is_dir()
                    if not images:
                        self.assertEqual(stream_tags(out), tags)
                    if options['codec'] == 'prores':
                        # What the frame header can say, it says; the rest stays as prores_ks wrote it,
                        # never ProRes code 0 (which FFmpeg reads back as a reserved transfer).
                        for said, written in zip(frame_tags(out), render_movie.prores_header_tags(tags)):
                            self.assertNotEqual(said, 'reserved')
                            if written != 'auto':
                                self.assertEqual(said, written)
                    lossy = options['codec'] in ('h264', 'hevc', 'av1')
                    worst, mean = difference(rgb48(out, None if images else tags[2]), reference)
                    self.assertLessEqual(mean, 2 if lossy else .8, f'{label}: {worst:.2f}/{mean:.3f} codes from the source')
                    if not lossy:
                        self.assertLessEqual(worst, 3.5, f'{label}: {worst:.2f}/{mean:.3f} codes from the source')

    def test_hdr_sources_tone_map_in_every_delivery_that_cannot_carry_hdr(self):
        # The 16-bit TIFF is the tone-mapped reference; a ProRes 4444 delivered as Rec. 709 matches it.
        deliveries = {'DPX': ({'codec': 'dpx'}, 2, .5), 'PNG 16-bit': ({'codec': 'png', 'profile': '16'}, 1, .2),
                      'OpenEXR': ({'codec': 'exr'}, 1, .2),
                      'ProRes 4444 as Rec. 709': ({'codec': 'prores', 'profile': '4444', 'colorSpace': 'rec709'}, 4, .6),
                      'H.264 High 10': ({'codec': 'h264', 'profile': 'high10', 'rateControl': 'crf', 'crf': 1}, None, 1.2),
                      'H.264 High 4:2:2': ({'codec': 'h264', 'profile': 'high422', 'rateControl': 'crf', 'crf': 1}, None, 1.2)}
        for source in ('pq.mov', 'hlg.mov'):
            reference = rgb48(self.render(source, f'{source}-tiff', {'codec': 'tiff'}))
            for label, (options, worst_limit, mean_limit) in deliveries.items():
                with self.subTest(source=source, delivery=label):
                    out = self.render(source, f'{source}-{label.replace(" ", "-").replace(":", "")}', options)
                    if not out.is_dir():
                        self.assertEqual(stream_tags(out), ('bt709', 'bt709', 'bt709'))
                    worst, mean = difference(rgb48(out, None if out.is_dir() else 'bt709'), reference)
                    self.assertLessEqual(mean, mean_limit, f'{label}: {worst:.2f}/{mean:.3f} codes from the TIFF')
                    if worst_limit is not None:
                        self.assertLessEqual(worst, worst_limit, f'{label}: {worst:.2f}/{mean:.3f} codes from the TIFF')

    def test_a_dpx_header_says_what_its_frames_hold(self):
        cases = {'bt601-10.mp4': (8, 8), 'pal.mp4': (7, 7), 'pq.mov': (6, 6), 'sdr2020.mp4': (6, 4), 'p3.mp4': (4, 4)}
        for source, codes in cases.items():
            with self.subTest(source=source):
                out = self.render(source, f'{source}-header-dpx', {'codec': 'dpx'})
                frames = sorted(path for path in out.iterdir() if path.suffix == '.dpx')
                self.assertEqual(len(frames), 5)
                for frame in frames:
                    header = frame.read_bytes()[:1024]
                    self.assertIn(header[:4], (b'SDPX', b'XPDS'))
                    self.assertEqual((header[801], header[802]), codes, frame.name)


class TagNames(unittest.TestCase):
    """Each sink gets names it accepts."""
    def test_prores_frame_header(self):
        cases = {('smpte170m', 'smpte170m', 'smpte170m'): ('smpte170m', 'bt709', 'smpte170m'),
                 ('bt470bg', 'bt470bg', 'bt470bg'): ('bt470bg', 'auto', 'smpte170m'),
                 ('bt2020', 'bt2020-10', 'bt2020nc'): ('bt2020', 'bt709', 'bt2020nc'),
                 ('bt2020', 'smpte2084', 'bt2020nc'): ('bt2020', 'smpte2084', 'bt2020nc'),
                 ('bt2020', 'arib-std-b67', 'bt2020nc'): ('bt2020', 'arib-std-b67', 'bt2020nc'),
                 ('smpte432', 'iec61966-2-1', 'bt709'): ('smpte432', 'auto', 'bt709'),
                 ('jedec-p22', 'smpte240m', 'fcc'): ('auto', 'auto', 'auto')}
        for profile, expected in cases.items():
            with self.subTest(profile=profile):
                self.assertEqual(render_movie.prores_header_tags(profile), expected)

    def test_ffmpeg_options_spell_the_bt470_transfers_their_own_way(self):
        self.assertEqual(render_movie._tag_options(('bt470bg', 'bt470bg', 'bt470bg')), ('bt470bg', 'gamma28', 'bt470bg'))
        self.assertEqual(render_movie._tag_options(('bt470m', 'bt470m', 'fcc')), ('bt470m', 'gamma22', 'fcc'))
        self.assertEqual(render_movie._tag_options(('bt709', 'bt709', 'bt709')), ('bt709', 'bt709', 'bt709'))

    def test_x265_and_av1_get_names_and_codes_they_know(self):
        spec = delivery.normalize({'codec': 'hevc', 'profile': 'main10'})
        params = delivery.encoder_args(spec, 25, ('jedec-p22', 'bt470bg', 'bt470bg'))
        x265 = params[params.index('-x265-params')+1]
        self.assertIn('colorprim=unknown:transfer=bt470bg:colormatrix=bt470bg', x265)
        spec = delivery.normalize({'codec': 'av1', 'profile': 'main10', 'rateControl': 'crf', 'crf': 30})
        params = delivery.encoder_args(spec, 25, ('smpte432', 'iec61966-2-1', 'bt709'))
        svt = params[params.index('-svtav1-params')+1]
        self.assertIn('color-primaries=12:transfer-characteristics=13:matrix-coefficients=1', svt)

    def test_dpx_codes(self):
        self.assertEqual(render_movie.dpx_colour_codes(('bt709', 'bt709', 'bt709')), (6, 6))
        self.assertEqual(render_movie.dpx_colour_codes(('smpte170m', 'smpte170m', 'smpte170m')), (8, 8))
        self.assertEqual(render_movie.dpx_colour_codes(('bt470bg', 'smpte170m', 'bt470bg')), (7, 7))
        self.assertEqual(render_movie.dpx_colour_codes(('bt2020', 'bt2020-10', 'bt2020nc')), (6, 4))
        self.assertEqual(render_movie.dpx_colour_codes(('bt709', 'iec61966-2-1', 'bt709')), (4, 6))


if __name__ == '__main__':
    unittest.main()
