"""Runs the reference's AAF tests one by one against the native writer and counts, per test,
whether it passed and how many times it started the `splice-aaf` binary.

    SPLICE_AAF_WRITER=native/target/release/splice-aaf python native/splice-aaf/tools/conformance.py [log.jsonl]

Run from the repository root with pyaaf2 and olefile installed (tests/aaf-test-requirements.txt).
Prints one line per test and a total. Exits 1 when the independent readers are missing, when the
tests found are not exactly EXPECTED, when a test fails, when a test is skipped that is not in
ALLOWED_SKIPS (none with SPLICE_SLOW_TESTS=1), or when a test passes without starting the binary.
``--self-test`` checks those rules on made-up results.
"""
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, os.getcwd())
MODULES = ['tests.test_aaf_container', 'tests.test_aaf_export']
#: every test the gate must see run; a test added to or removed from the modules is a change here too
EXPECTED = [f'tests.test_aaf_container.{t}' for t in (
    'Container.test_difat_sectors_in_a_file_past_109_fat_sectors', 'Container.test_names_are_checked',
    'Container.test_the_reader_catches_a_broken_fat_chain', 'Container.test_trees_of_every_shape_read_back_exactly',
    'StoredFormat.test_aaf_stored_format', 'StoredFormat.test_broadcast_wavs_open_in_the_wave_module',
    'StoredFormat.test_bwf_header_layout')] + [f'tests.test_aaf_export.{t}' for t in (
    'Cleanup.test_a_failure_part_way_leaves_no_wavs', 'ConsolidatedTiming.test_all_frame_rates_and_sample_rates',
    'Edges.test_bad_options_are_refused', 'Edges.test_crossfade_is_a_transition',
    'Edges.test_multicam_and_nested_sound_is_flattened',
    'Edges.test_unicode_names_overruns_zero_length_overlaps_and_disabled_clips',
    'Fades.test_fade_shapes_match_splices_own_mix', 'Fades.test_fade_transitions_have_the_reference_structure',
    'Fades.test_gain_and_legacy_clip_modes', 'Linked.test_linked_clips_point_at_the_original_files',
    'NestedSound.test_a_trimmed_nested_ramp_keeps_its_edge_levels',
    'NestedSound.test_multicam_inside_a_nested_sequence_is_sample_exact', 'NestedSound.test_nested_within_nested',
    'Pan.test_constant_track_pan_is_on_the_track_and_moving_pan_on_the_clips',
    'Pan.test_track_pan_automation_moves_on_the_clips', 'QueueTurnover.test_aaf_only_consolidated_package',
    'QueueTurnover.test_aaf_only_turnover_of_a_sound_only_timeline', 'QueueTurnover.test_bad_settings_are_refused_when_queued',
    'QueueTurnover.test_reference_movie_and_picture_guide_track', 'Report.test_loss_report_lists_what_aaf_cannot_carry',
    'Scale.test_two_hundred_and_twenty_clips', 'SmallSpecPoints.test_relative_urls_are_percent_encoded')]
#: the only skip allowed: the 470 MB file, opt-in (SPLICE_SLOW_TESTS=1) for the reference too
SLOW = 'tests.test_aaf_container.Container.test_difat_sectors_in_a_file_past_109_fat_sectors'


def allowed_skips():
    return set() if os.environ.get('SPLICE_SLOW_TESTS') == '1' else {SLOW}


def verdict(rows, expected, allowed):
    """The gate's problems with ``rows`` (``[{test, status, binaryRuns}]``); empty when it passes."""
    problems = []
    found = [r['test'] for r in rows]
    missing, extra = sorted(set(expected) - set(found)), sorted(set(found) - set(expected))
    if missing:
        problems.append(f'{len(missing)} expected tests did not run: {missing}')
    if extra:
        problems.append(f'{len(extra)} tests are not in the expected list: {extra}')
    for r in rows:
        if r['status'] == 'FAIL':
            problems.append(f"{r['test']} failed")
        elif r['status'] == 'skip' and r['test'] not in allowed:
            problems.append(f"{r['test']} was skipped")
        elif r['status'] == 'pass' and not r['binaryRuns']:
            problems.append(f"{r['test']} passed without starting the binary")
    return problems


def self_test():
    allowed = {SLOW}
    good = [{'test': t, 'status': 'skip' if t == SLOW else 'pass', 'binaryRuns': 0 if t == SLOW else 1} for t in EXPECTED]
    assert verdict(good, EXPECTED, allowed) == [], verdict(good, EXPECTED, allowed)
    # pyaaf2 missing: the reader tests skip themselves
    no_reader = [dict(r, status='skip', binaryRuns=0) if 'test_aaf_export' in r['test'] else r for r in good]
    assert len(verdict(no_reader, EXPECTED, allowed)) == 22
    assert verdict(good[1:], EXPECTED, allowed) and verdict(good + [dict(good[0], test='x')], EXPECTED, allowed)
    assert verdict([dict(good[1], binaryRuns=0)] + good[:1] + good[2:], EXPECTED, allowed)
    assert verdict([dict(good[1], status='FAIL')] + good[:1] + good[2:], EXPECTED, allowed)
    assert verdict(good, EXPECTED, set()), 'with SPLICE_SLOW_TESTS=1 the slow test may not skip'
    print('conformance gate self-test: ok')


def tests():
    loader = unittest.TestLoader()
    for module in MODULES:
        suite = loader.loadTestsFromName(module)
        stack = [suite]
        while stack:
            item = stack.pop(0)
            if isinstance(item, unittest.TestSuite):
                stack = list(item) + stack
            else:
                yield item.id()


def main():
    if sys.argv[1:] == ['--self-test']:
        self_test()
        return
    if not os.environ.get('SPLICE_AAF_WRITER'):
        sys.exit('set SPLICE_AAF_WRITER to the splice-aaf binary')
    try:
        import aaf2  # noqa: F401
        import olefile  # noqa: F401
    except ImportError as error:
        sys.exit(f'the independent AAF readers are missing ({error}): install tests/aaf-test-requirements.txt')
    out = Path(sys.argv[1]) if len(sys.argv) > 1 else None
    rows = []
    for test in tests():
        with tempfile.NamedTemporaryFile(suffix='.jsonl', delete=False) as log:
            log_path = log.name
        env = dict(os.environ, SPLICE_AAF_LOG=log_path, SPLICE_AAF_TEST=test)
        run = subprocess.run([sys.executable, '-m', 'unittest', test], capture_output=True, text=True, env=env, timeout=1800)
        calls = [json.loads(line) for line in Path(log_path).read_text().splitlines() if line.strip()]
        os.unlink(log_path)
        tail = run.stderr.strip().splitlines()[-1] if run.stderr.strip() else ''
        skipped = 'skipped' in tail
        status = 'pass' if run.returncode == 0 and not skipped else 'skip' if run.returncode == 0 else 'FAIL'
        commands = sorted({' '.join(c['command']) for c in calls})
        rows.append({'test': test, 'status': status, 'binaryRuns': len(calls), 'commands': commands})
        print(f"{status:4} {len(calls):4} runs  {test}  {', '.join(commands)}", flush=True)
        if status == 'FAIL':
            print(run.stderr[-3000:], flush=True)
    passed = sum(r['status'] == 'pass' for r in rows)
    native = sum(r['status'] == 'pass' and r['binaryRuns'] > 0 for r in rows)
    print(f'{len(rows)} tests: {passed} pass ({native} started the binary), '
          f"{sum(r['status'] == 'skip' for r in rows)} skipped, {sum(r['status'] == 'FAIL' for r in rows)} failed")
    if out:
        out.write_text(''.join(json.dumps(r) + '\n' for r in rows))
    problems = verdict(rows, EXPECTED, allowed_skips())
    for problem in problems:
        print(f'GATE: {problem}', flush=True)
    sys.exit(1 if problems else 0)


if __name__ == '__main__':
    main()
