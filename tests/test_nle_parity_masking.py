"""The NLE parity scripts compare ids by their wiring, not as one masked value."""
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / 'tests'))

import nle_premiere_parity  # noqa: E402
import nle_resolve_write_parity as resolve_parity  # noqa: E402

A, B, C = ('0e1a7c2e-1111-4aaa-8bbb-000000000001', '0e1a7c2e-2222-4aaa-9bbb-000000000002',
           '0e1a7c2e-3333-4aaa-abbb-000000000003')


class ParityMasking(unittest.TestCase):
    def test_resolve_rows_pointing_at_the_wrong_id_differ(self):
        # Two clips each pointing at its own media item, against both pointing at the first.
        right = {'Media': [(A, 'pic'), (B, 'snd')], 'Clip': [('c1', A), ('c2', B)]}
        wrong = {'Media': [(A, 'pic'), (C, 'snd')], 'Clip': [('c1', A), ('c2', A)]}
        self.assertNotEqual(resolve_parity.canonical(right), resolve_parity.canonical(wrong))
        # Fresh random ids with the same wiring compare equal.
        fresh = {'Media': [(C, 'pic'), (A, 'snd')], 'Clip': [('c1', C), ('c2', A)]}
        self.assertEqual(resolve_parity.canonical(right), resolve_parity.canonical(fresh))
        # And an id inside a UTF-16 blob is the same id as in text.
        blob = {'Media': [(A, 'pic')], 'Bin': [(A.encode('utf-16-be'),)]}
        out = resolve_parity.canonical(blob)
        self.assertEqual(out['Bin'][0][0], out['Media'][0][0].encode('utf-16-be'))

    def test_premiere_link_groups_keep_who_is_linked_with_whom(self):
        clips = lambda *groups: {'clips': [{'id': f'c{i}', 'linkGroup': g} for i, g in enumerate(groups)], 'media': []}
        self.assertNotEqual(nle_premiere_parity._normal(clips('a', 'a', 'b', 'b')),
                            nle_premiere_parity._normal(clips('a', 'b', 'a', 'b')))
        self.assertEqual(nle_premiere_parity._normal(clips('a', 'a', 'b', 'b')),
                         nle_premiere_parity._normal(clips('x', 'x', 'y', 'y')))


if __name__ == '__main__':
    unittest.main()
