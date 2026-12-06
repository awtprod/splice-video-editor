"""Run the reference's Premiere and Resolve tests against the native ``splice-nleprojects``.

    python3 tests/nle_conformance.py native/target/release/splice-nleprojects [--summary out.json]

Every test runs with ``SPLICE_NLE_PROJECTS`` set (see ``tests/nle_projects.py``), unchanged. The
run fails on any failure that is not listed in ``EXPECTED`` below with its exact test id AND the
exception its traceback ends with; on a listed one that passes, is skipped or fails another way;
on any skip not in ``SKIPS`` (with its reason); and when fewer tests than
``MIN_TESTS_CALLING_THE_BINARY`` reached the binary. Each listed entry is a documented divergence or a part not ported yet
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

# Each listed failure: the test id, and the exception its traceback must end with (class, and
# text it contains). Any other failure, or a listed test failing another way, fails the run.
NEW_PREMIERE = ('ValueError', 'Saving a new Premiere project (one not opened from a .prproj) is not ported to the native Premiere writer yet')
EXPECTED = {
    'test_premiere.PremiereRoundTrip.test_wipe_alignment_resize_and_style_survive_native_save': NEW_PREMIERE,
    'test_premiere.PremiereRoundTrip.test_color_titles_and_dissolve': NEW_PREMIERE,
    'test_premiere.PremiereRoundTrip.test_new_project_saves_hidden_video_track': NEW_PREMIERE,
    'test_premiere.PremiereRoundTrip.test_sequence_start_timecode_and_drop_frame_round_trip': NEW_PREMIERE,
    'test_premiere.PremiereRoundTrip.test_title_and_video_lanes_save_as_one_track': NEW_PREMIERE,
    'test_premiere.PremiereRoundTrip.test_disabled_clips_save_as_disabled_track_items_and_reopen': NEW_PREMIERE,
    'test_premiere.PremiereRoundTrip.test_disabled_camera_clip_disables_its_placed_sound': NEW_PREMIERE,
    'test_premiere.PremiereRoundTrip.test_split_camera_sound_saves_linked_and_out_of_sync': NEW_PREMIERE,
}
# The only skips allowed under the switch, with text their reason contains.
SKIPS = {
    'test_resolve.LibraryTests.test_project_changing_during_copy_is_retried': 'patches os.stat inside the reference snapshot copy',
    'test_resolve.ZstdBoundaryTests.test_standard_library_output_is_bounded_while_decoding': 'patches the standard-library zstd decoder',
}
# Tests that must reach the binary at least this often (75 tests did when this was written);
# every listed failure must reach it too.
MIN_TESTS_CALLING_THE_BINARY = 75


def _short(test):
    return test.id().split('.', 1)[1] if test.id().startswith('tests.') else test.id()


def _final_exception(traceback_text):
    lines = [line for line in traceback_text.strip().splitlines() if line.strip()]
    return lines[-1] if lines else ''


def check(failures, skips, reached):
    """The problems with a run: a list of lines, empty when the run is as expected."""
    problems = []
    for test, text in sorted(failures.items()):
        last = _final_exception(text)
        expected = EXPECTED.get(test)
        if expected is None:
            problems.append(f'unexpected failure: {test}: {last}')
        elif not (last.startswith(expected[0] + ':') and expected[1] in last):
            problems.append(f'{test} failed another way than listed ({expected[0]}: ...{expected[1]}...): {last}')
    for test in sorted(set(EXPECTED) - set(failures)):
        problems.append(f'{test} is listed as failing but ' + ('was skipped' if test in skips else 'passed') + '; update the list')
    for test, why in sorted(skips.items()):
        if test not in SKIPS or SKIPS[test] not in why:
            problems.append(f'unexpected skip: {test}: {why}')
    for test in sorted(set(SKIPS) - set(skips)):
        problems.append(f'{test} is listed as skipped but ran; update the list')
    if len(reached) < MIN_TESTS_CALLING_THE_BINARY:
        problems.append(f'only {len(reached)} tests called the binary (at least {MIN_TESTS_CALLING_THE_BINARY} must)')
    for test in sorted(set(EXPECTED) - set(reached)):
        problems.append(f'{test} never called the binary')
    return problems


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
    failures = {_short(t): text for t, text in result.failures + result.errors}
    skipped = {_short(t): why for t, why in result.skipped}
    calls = [json.loads(line) for line in log.read_text().splitlines()] if log.exists() else []
    reached = sorted({c['test'] for c in calls})
    problems = check(failures, skipped, reached)
    summary = {
        'ran': result.testsRun, 'failed': sorted(failures), 'skipped': skipped,
        'expected_failures': {k: _final_exception(v) for k, v in failures.items() if k in EXPECTED},
        'problems': problems,
        'tests_that_called_the_binary': len(reached), 'binary_calls': len(calls),
        'calls_by_command': {cmd: sum(1 for c in calls if c['command'] == cmd) for cmd in sorted({c['command'] for c in calls})},
    }
    print(json.dumps(summary, indent=1))
    if args.summary:
        Path(args.summary).write_text(json.dumps(summary, indent=1))
    return 1 if problems else 0


if __name__ == '__main__':
    sys.exit(main())
