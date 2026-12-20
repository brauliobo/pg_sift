"""Fixture repositories and the selftest of the ledger."""
from __future__ import annotations

import os
import tempfile
from typing import Dict, Optional

from case_ledger.build import build_ledger
from case_ledger.formats import _is_f1_skipped
from case_ledger.tree import _git
from case_ledger.validate import validate_ledger


def _init_fixture_repo(path: str) -> None:
    _git(path, 'init', '-q')


def _commit_fixture(path: str, files: Dict[str, Optional[str]], msg: str) -> str:
    for rel, content in files.items():
        full = os.path.join(path, rel)
        if content is None:
            if os.path.exists(full):
                os.remove(full)
        else:
            os.makedirs(os.path.dirname(full), exist_ok=True)
            with open(full, 'w', encoding='utf-8') as fh:
                fh.write(content)
    _git(path, 'add', '-A')
    _git(
        path,
        '-c', 'user.name=Test User',
        '-c', 'user.email=test@example.com',
        'commit', '-q', '--allow-empty', '-m', msg,
    )
    return _git(path, 'rev-parse', 'HEAD').stdout.strip()


def selftest() -> int:
    bad = 0
    tmp_parent = '/dev/shm' if os.path.isdir('/dev/shm') else None
    with tempfile.TemporaryDirectory(dir=tmp_parent) as d:
        _init_fixture_repo(d)
        base = _commit_fixture(d, {
            'test/sql/agg/a.sql': 'SELECT 1;\nSELECT 2;\n',
            'test/expected/agg/a.out': ' ?column?\n----------\n        1\n(1 row)\n',
            'test/sql/agg/b.sql': '\\ir test/common/sql/agg/h.sql\n',
            'test/common/sql/agg/h.sql': 'SELECT 10;\n',
            'test/expected/agg/b.out': ' ?column?\n----------\n       10\n(1 row)\n',
            'scripts/ci/format1-skip.txt': '',
            'scripts/ci/smoke.txt': 'agg/a\n',
        }, 'base')

        # 1. Exact byte move passes
        head_move = _commit_fixture(d, {
            'test/sql/agg/a.sql': None,
            'test/expected/agg/a.out': None,
            'test/sql/agg/a_moved.sql': 'SELECT 1;\nSELECT 2;\n',
            'test/expected/agg/a_moved.out': ' ?column?\n----------\n        1\n(1 row)\n',
            'scripts/ci/smoke.txt': 'agg/a_moved\n',
        }, 'exact move')
        led = build_ledger(d, base, head_move)
        if led['errors'] or not led['exact_moves']:
            print(f'FAIL: exact move should pass: errors={led["errors"]} moves={led["exact_moves"]}')
            bad = 1

        # 2. Lost F1 tuple fails (via format1-skip.txt installcheck- entry on surviving test)
        head_lost_f1 = _commit_fixture(d, {
            'scripts/ci/format1-skip.txt': 'installcheck-col/f2/* installcheck-agg/a_moved\n',
        }, 'drop f1')
        led2 = build_ledger(d, head_move, head_lost_f1)
        if not any('lost_variant_tuple' in e for e in led2['errors']):
            print(f'FAIL: lost F1 tuple should fail: {led2["errors"]}')
            bad = 1

        # 2b. Prefix wildcard with installcheck- matches subtrees; bare stem without prefix does not
        if not _is_f1_skipped('col/f2/foo', ['installcheck-col/f2/*']):
            print('FAIL: installcheck-col/f2/* should match col/f2/foo')
            bad = 1
        if _is_f1_skipped('agg/a_moved', ['installcheck-col/f2/*']):
            print('FAIL: installcheck-col/f2/* should not match agg/a_moved')
            bad = 1

        # 3. Deletion without successor fails
        head_del = _commit_fixture(d, {
            'test/sql/agg/b.sql': None,
            'test/expected/agg/b.out': None,
        }, 'delete b')
        led3 = build_ledger(d, head_move, head_del)
        if not any('unmapped_case' in e for e in led3['errors']):
            print(f'FAIL: unmapped deletion should fail: {led3["errors"]}')
            bad = 1

        # 4. Typo in explicit mapping fails
        led4 = build_ledger(d, head_move, head_del, explicit_mappings=[
            {'old_case': 'sql:agg/b', 'new_case': 'sql:agg/nonexistent'}
        ])
        if not any('typo' in e for e in led4['errors']):
            print(f'FAIL: mapping typo should fail: {led4["errors"]}')
            bad = 1

        # 5. Broken nested include fails
        head_bad_inc = _commit_fixture(d, {
            'test/sql/agg/b.sql': '\\ir test/common/sql/agg/h.sql\n',
            'test/common/sql/agg/h.sql': '\\ir missing.sql\n',
            'test/expected/agg/b.out': 'ok\n',
        }, 'broken nested include')
        led5 = build_ledger(d, head_move, head_bad_inc)
        if not any('resolves to missing' in e for e in led5['errors']):
            print(f'FAIL: broken nested include should fail: {led5["errors"]}')
            bad = 1

        # 6. Many-to-one with differing obligations fails; identical obligations passes
        sample_led = {
            'old_cases': {
                'sql:a': {'assertions': [{'ordinal': 1}], 'ambient_formats': ['f2'], 'expected_variants': ['default']},
                'sql:b': {'assertions': [{'ordinal': 1}], 'ambient_formats': ['f2'], 'expected_variants': ['default']},
            },
            'new_cases': {
                'sql:c': {'assertions': [{'ordinal': 1}], 'ambient_formats': ['f2'], 'expected_variants': ['default']},
            },
            'rows': [
                {'old_case': 'sql:a', 'old_ordinal': 1, 'new_case': 'sql:c', 'new_ordinal': 1,
                 'setup': 's', 'data': 'd1', 'repetition': '1', 'state': 'clean', 'session': '1',
                 'variant': 'f2:default', 'oracle': 'query', 'trigger': 'std', 'defect_sensitivity': 'q'},
                {'old_case': 'sql:b', 'old_ordinal': 1, 'new_case': 'sql:c', 'new_ordinal': 1,
                 'setup': 's', 'data': 'd2', 'repetition': '1', 'state': 'clean', 'session': '1',
                 'variant': 'f2:default', 'oracle': 'query', 'trigger': 'std', 'defect_sensitivity': 'q'},
            ],
        }
        m2o_errs = validate_ledger(sample_led)
        if not any('invalid_many_to_one' in e for e in m2o_errs):
            print(f'FAIL: differing many-to-one should fail: {m2o_errs}')
            bad = 1
        sample_led['rows'][1]['data'] = 'd1'
        if validate_ledger(sample_led):
            print(f'FAIL: identical many-to-one should pass: {validate_ledger(sample_led)}')
            bad = 1

        # 7. A deleted alternate is a lost variant unless alternates.allow records its removal;
        # then a byte-identical sibling carries it, else the main output does
        alt_base = _commit_fixture(d, {
            'test/sql/agg/v.sql': 'SELECT 1;\n',
            'test/expected/agg/v.out': 'one\n',
            'test/expected/agg/v_1.out': 'two\n',
            'test/expected/agg/v_2.out': 'two\n',
            'test/expected/agg/v_3.out': 'three\n',
        }, 'alternates')
        alt_gone = _commit_fixture(d, {'test/expected/agg/v_2.out': None, 'test/expected/agg/v_3.out': None}, 'drop')
        if not any('lost_variant_tuple' in e for e in build_ledger(d, alt_base, alt_gone)['errors']):
            print('FAIL: an unrecorded alternate deletion should fail')
            bad = 1
        alt_retired = _commit_fixture(d, {
            'scripts/check/alternates.allow': ''.join(
                f'removed\ttest/expected/agg/v_{n}.out\t17 18 18-arm64 19\t\n' for n in (2, 3)),
        }, 'record removals')
        led7 = build_ledger(d, alt_base, alt_retired)
        carried = {r['old_variant']: r['variant'] for r in led7['rows'] if r['old_variant'][3:] in ('_2', '_3')}
        want = {'f2:_2': 'f2:_1', 'f1:_2': 'f1:_1', 'f2:_3': 'f2:default', 'f1:_3': 'f1:default'}
        if led7['errors'] or carried != want:
            print(f'FAIL: recorded removals should be carried by their sibling or main output: {led7["errors"]} {carried}')
            bad = 1

        # 8. Skipping a test on Format 1 loses its f1 tuples unless the test sets the format of every object it creates
        fmt_base = _commit_fixture(d, {
            'test/sql/agg/pinned.sql': 'SET sift.test_create_format1 = on;\nCREATE TABLE t(id int) USING sift_table;\n',
            'test/expected/agg/pinned.out': 'pinned\n',
            'test/sql/agg/ambient.sql': 'CREATE TABLE t(id int) USING sift_table;\n',
            'test/expected/agg/ambient.out': 'ambient\n',
            'scripts/ci/format1-skip.txt': '',
        }, 'format tests')
        fmt_skip = _commit_fixture(d, {
            'scripts/ci/format1-skip.txt': 'installcheck-agg/pinned installcheck-agg/ambient\n',
        }, 'skip on f1')
        led8 = build_ledger(d, fmt_base, fmt_skip)
        lost = {e.split('#')[0] for e in led8['errors']}
        pinned = {r['old_variant']: r['variant'] for r in led8['rows'] if r['old_case'] == 'sql:agg/pinned'}
        if lost != {'lost_variant_tuple: sql:agg/ambient'} or pinned != {'f2:default': 'f2:default', 'f1:default': 'f2:default'}:
            print(f'FAIL: only a format-pinned test may drop its Format 1 run: {led8["errors"]} {pinned}')
            bad = 1

        # 9. Replacing two session SET statements with one shifts later query ordinals cleanly;
        # deleting a query statement still fails with unmapped_ordinal
        ord_base = _commit_fixture(d, {
            'test/sql/agg/shift.sql': (
                'SET seq_page_cost = 10000;\n'
                'SET random_page_cost = 10000;\n'
                'SELECT 1;\n'
                'SELECT 2;\n'
            ),
            'test/expected/agg/shift.out': 'ok\n',
        }, 'ordinal shift base')
        ord_set = _commit_fixture(d, {
            'test/sql/agg/shift.sql': (
                'SET sift.agg_force = on;\n'
                'SELECT 1;\n'
                'SELECT 2;\n'
            ),
            'test/expected/agg/shift.out': 'ok\n',
        }, 'collapse session SETs')
        led9 = build_ledger(d, ord_base, ord_set)
        mapped = {
            r['old_ordinal']: r['new_ordinal']
            for r in led9['rows']
            if r['old_case'] == 'sql:agg/shift' and r['old_variant'] == 'f2:default'
        }
        if led9['errors'] or mapped != {1: 1, 3: 2, 4: 3}:
            print(f'FAIL: collapsing two SETs should shift later ordinals cleanly: {led9["errors"]} {mapped}')
            bad = 1
        ord_del_q = _commit_fixture(d, {
            'test/sql/agg/shift.sql': (
                'SET sift.agg_force = on;\n'
                'SELECT 2;\n'
            ),
            'test/expected/agg/shift.out': 'ok\n',
        }, 'delete query statement')
        led9b = build_ledger(d, ord_set, ord_del_q)
        if not any('unmapped_ordinal' in e for e in led9b['errors']):
            print(f'FAIL: deleting a query statement should fail with unmapped_ordinal: {led9b["errors"]}')
            bad = 1

    if not bad:
        print('case-ledger: selftest ok (10 cases)')
    return bad
