"""The NLE parity scripts compare ids by their wiring, not as one masked value."""
import sys
import unittest
from unittest import mock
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

    def test_resolve_numbering_does_not_depend_on_row_order(self):
        # The review's case: two id-only rows, referenced by a red and a blue row; reversing the
        # id-only rows (SQL promises no order) changes nothing.
        wired = {'A': [(A,), (B,)], 'B': [(A, 'red'), (B, 'blue')]}
        reversed_rows = {'A': [(B,), (A,)], 'B': [(A, 'red'), (B, 'blue')]}
        self.assertEqual(resolve_parity.canonical(wired), resolve_parity.canonical(reversed_rows))
        # Every table reversed, and fresh ids, as well.
        fresh = {'A': [(C,), (A,)], 'B': [(A, 'blue'), (C, 'red')]}
        self.assertEqual(resolve_parity.canonical(wired), resolve_parity.canonical(fresh))
        # Rewired (red and blue on one id) still differs, in either order.
        shared = {'A': [(A,), (B,)], 'B': [(A, 'red'), (A, 'blue')]}
        self.assertNotEqual(resolve_parity.canonical(wired), resolve_parity.canonical(shared))
        self.assertNotEqual(resolve_parity.canonical(reversed_rows), resolve_parity.canonical(shared))
        # Ties only the next table breaks: a chain of id-only rows, told apart two links away.
        D = '0e1a7c2e-4444-4aaa-bbbb-000000000004'
        chain = {'A': [(A,), (B,)], 'L': [(A, C), (B, D)], 'T': [(C, 'red'), (D, 'blue')]}
        flipped = {'A': [(B,), (A,)], 'L': [(B, D), (A, C)], 'T': [(D, 'blue'), (C, 'red')]}
        swapped = {'A': [(A,), (B,)], 'L': [(A, D), (B, C)], 'T': [(C, 'red'), (D, 'blue')]}
        self.assertEqual(resolve_parity.canonical(chain), resolve_parity.canonical(flipped))
        # (Swapping which link leads where is the same graph up to renaming: equal too.)
        self.assertEqual(resolve_parity.canonical(chain), resolve_parity.canonical(swapped))
        # Both links leading to one id is different wiring, found two links away.
        joined = {'A': [(A,), (B,)], 'L': [(A, C), (B, C)], 'T': [(C, 'red'), (D, 'blue')]}
        self.assertNotEqual(resolve_parity.canonical(chain), resolve_parity.canonical(joined))
        # An id in a UTF-16 blob counts as the same id while refining.
        blob = {'A': [(A,), (B,)], 'B': [(A.encode('utf-16-be'), 'red'), (B.encode('utf-16-be'), 'blue')]}
        blob_rev = {'A': [(B,), (A,)], 'B': [(B.encode('utf-16-be'), 'blue'), (A.encode('utf-16-be'), 'red')]}
        self.assertEqual(resolve_parity.canonical(blob), resolve_parity.canonical(blob_rev))

    def test_resolve_numbering_breaks_symmetric_ties_the_same_way(self):
        # The review's case: a four-id cycle (A->B->C->D->A) looks the same from each id, so
        # refinement alone leaves them tied; its rows reversed must still give the same tables.
        D = '0e1a7c2e-4444-4aaa-bbbb-000000000004'
        rows = [(A, B), (B, C), (C, D), (D, A)]
        cycle = resolve_parity.canonical({'Edges': rows})
        self.assertEqual(cycle, resolve_parity.canonical({'Edges': rows[::-1]}))
        for start in range(4):
            rotated = rows[start:] + rows[:start]
            self.assertEqual(cycle, resolve_parity.canonical({'Edges': rotated}))
        # Two 2-cycles are not one 4-cycle, and a cycle the other way round is the same shape.
        self.assertNotEqual(cycle, resolve_parity.canonical({'Edges': [(A, B), (B, A), (C, D), (D, C)]}))
        self.assertEqual(cycle, resolve_parity.canonical({'Edges': [(B, A), (C, B), (D, C), (A, D)]}))

    def test_resolve_numbering_fails_loudly_past_its_cap(self):
        ids = [f'0e1a7c2e-5555-4aaa-8bbb-{n:012d}' for n in range(12)]
        with mock.patch.object(resolve_parity, 'MAX_REFINEMENTS', 50):
            with self.assertRaises(resolve_parity.CanonicalTooHard):
                resolve_parity.canonical({'Ring': [(ids[n], ids[(n + 1) % 12]) for n in range(12)],
                                          'Free': [(i,) for i in ids]})

    def test_premiere_link_groups_keep_who_is_linked_with_whom(self):
        clips = lambda *groups: {'clips': [{'id': f'c{i}', 'linkGroup': g} for i, g in enumerate(groups)], 'media': []}
        self.assertNotEqual(nle_premiere_parity._normal(clips('a', 'a', 'b', 'b')),
                            nle_premiere_parity._normal(clips('a', 'b', 'a', 'b')))
        self.assertEqual(nle_premiere_parity._normal(clips('a', 'a', 'b', 'b')),
                         nle_premiere_parity._normal(clips('x', 'x', 'y', 'y')))


if __name__ == '__main__':
    unittest.main()
