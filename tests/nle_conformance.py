"""Run the reference's Premiere and Resolve tests against the native ``splice-nleprojects``.

    python3 tests/nle_conformance.py native/target/release/splice-nleprojects [--summary out.json]

Every test runs with ``SPLICE_NLE_PROJECTS`` set (see ``tests/nle_projects.py``), unchanged. The
run fails on any failure not listed in ``EXPECTED`` below, and on a listed one that now passes
(so the list stays true). Each listed entry is a documented divergence or a part not ported yet
(``docs/native/architecture.md``, "Premiere and Resolve projects"). The summary counts how many
tests really called the binary, from the call log ``nle_projects`` writes.
"""
import argparse
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MODULES = ('tests.test_premiere', 'tests.test_resolve')

NEW_PREMIERE = 'saving a new Premiere project (no premiereOriginal) is not ported to the native writer yet'
EXPECTED = {
    'test_premiere.PremiereRoundTrip.test_wipe_alignment_resize_and_style_survive_native_save': NEW_PREMIERE,
    'test_premiere.PremiereRoundTrip.test_color_titles_and_dissolve': NEW_PREMIERE,
    'test_premiere.PremiereRoundTrip.test_new_project_saves_hidden_video_track': NEW_PREMIERE,
    'test_premiere.PremiereRoundTrip.test_sequence_start_timecode_and_drop_frame_round_trip': NEW_PREMIERE,
    'test_premiere.PremiereRoundTrip.test_title_and_video_lanes_save_as_one_track': NEW_PREMIERE,
    'test_premiere.PremiereRoundTrip.test_disabled_clips_save_as_disabled_track_items_and_reopen': NEW_PREMIERE,
    'test_premiere.PremiereRoundTrip.test_disabled_camera_clip_disables_its_placed_sound': NEW_PREMIERE,
    'test_premiere.PremiereRoundTrip.test_split_camera_sound_saves_linked_and_out_of_sync': NEW_PREMIERE,
    'test_resolve.ZstdBoundaryTests.test_block_output_is_bounded_while_matches_are_copied':
        'ruzstd refuses this hand-built frame for a missing literal, not for the block size the reference names',
}
# Pass or fail by timing alone: the fixture builds the .drp twice and the zip records the time.
FLAKY = {'test_resolve.DrpImportTests.test_original_stays_out_of_the_model'}


def _short(test):
    return test.id().split('.', 1)[1] if test.id().startswith('tests.') else test.id()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('binary')
    parser.add_argument('--summary')
    args = parser.parse_args()
    log = Path(tempfile.mkdtemp(prefix='nle-conformance-')) / 'calls.jsonl'
    os.environ['SPLICE_NLE_PROJECTS'] = str(Path(args.binary).resolve())
    os.environ['SPLICE_NLE_PROJECTS_LOG'] = str(log)
    sys.path.insert(0, str(ROOT))
    os.chdir(ROOT)
    suite = unittest.defaultTestLoader.loadTestsFromNames(MODULES)
    result = unittest.TextTestRunner(verbosity=2, stream=sys.stdout).run(suite)
    failed = {_short(t) for t, _ in result.failures + result.errors}
    skipped = {_short(t): why for t, why in result.skipped}
    calls = [json.loads(line) for line in log.read_text().splitlines()] if log.exists() else []
    reached = sorted({c['test'] for c in calls})
    unexpected = sorted(failed - set(EXPECTED) - FLAKY)
    now_passing = sorted(set(EXPECTED) - failed - set(skipped))
    summary = {
        'ran': result.testsRun, 'failed': sorted(failed), 'skipped': skipped,
        'expected_failures': {k: v for k, v in EXPECTED.items() if k in failed},
        'unexpected_failures': unexpected, 'listed_but_passing': now_passing,
        'tests_that_called_the_binary': len(reached), 'binary_calls': len(calls),
        'calls_by_command': {cmd: sum(1 for c in calls if c['command'] == cmd) for cmd in sorted({c['command'] for c in calls})},
    }
    print(json.dumps(summary, indent=1))
    if args.summary:
        Path(args.summary).write_text(json.dumps(summary, indent=1))
    return 1 if unexpected or now_passing else 0


if __name__ == '__main__':
    sys.exit(main())
