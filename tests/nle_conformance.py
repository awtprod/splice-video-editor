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
MODULES = ('tests.test_premiere', 'tests.test_resolve', 'tests.test_resolve_write')

# Each listed failure: the test id, and the exception its traceback must end with (class, and
# text it contains). Any other failure, or a listed test failing another way, fails the run.
EXPECTED = {}
# The only skips allowed under the switch, with text their reason contains.
SKIPS = {
    'test_resolve.LibraryTests.test_project_changing_during_copy_is_retried': 'patches os.stat inside the reference snapshot copy',
    'test_resolve.ZstdBoundaryTests.test_standard_library_output_is_bounded_while_decoding': 'patches the standard-library zstd decoder',
    # The save tests that inject faults or races by patching the reference writer's own functions
    # (a patch cannot reach a subprocess). The binary's self-checks, lock and no-replace rename
    # are tested natively (cargo test: resolve::place, resolve::save) and by every save, whose
    # self-check must pass.
    'test_resolve_write.SafetyTests.test_a_failure_leaves_nothing_in_the_library':
        'patches Writer.apply, save._copy_seed and save.read_back',
    'test_resolve_write.SafetyTests.test_the_project_is_staged_beside_and_moved_in_with_one_rename':
        'spies on place.move_no_replace',
    'test_resolve_write.SafetyTests.test_two_saves_of_one_name_one_wins_the_other_fails_cleanly':
        'slows Writer.apply',
    'test_resolve_write.SafetyTests.test_a_full_disk_while_copying_the_seed_is_a_clean_refusal':
        'patches shutil.copyfile',
    'test_resolve_write.TransitionChangeTests.test_the_self_check_compares_transitions_per_cut':
        'patches Writer._transitions',
    'test_resolve_write.TransitionChangeTests.test_a_replacement_refused_for_overlap_leaves_the_resolve_crossfade':
        'patches writer.first_overlap',
    'test_resolve_write.MediaStartSaveTests.test_inserts_from_media_with_two_starts_are_refused_and_reported_per_clip':
        'patches items.media_view',
    'test_resolve_write.SelfCheckMutantTests.test_an_unmeant_row_change_fails_the_self_check':
        'plants a fault through Writer.apply',
    'test_resolve_write.SelfCheckMutantTests.test_an_item_read_back_elsewhere_than_meant_fails_the_self_check':
        'plants a fault through Writer.apply',
    'test_resolve_write.SelfCheckMutantTests.test_a_disabled_flag_read_back_otherwise_fails_the_self_check':
        'plants a fault through Writer.apply',
    'test_resolve_write.SelfCheckMutantTests.test_a_lost_journal_mode_fails_the_self_check':
        'plants a fault through Writer.apply',
    'test_resolve_write.SelfCheckMutantTests.test_a_changed_page_size_fails_the_self_check':
        'plants a fault through Writer.apply',
    'test_resolve_write.SelfCheckMutantTests.test_a_sidecar_left_beside_the_project_fails_even_a_check':
        'plants a fault through Writer.apply',
}
# Tests that must reach the binary at least this often (109 did when this was written: 75 of the
# open tests and 34 of the save tests); every listed failure must reach it too.
MIN_TESTS_CALLING_THE_BINARY = 109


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
