#!/usr/bin/env python3
"""Golden negative and positive control selftests for coverage-equivalence.

Exercises every required negative control (missing gcov edge, duplicate/typo
mapping, NULL->empty, swapped ordered rows, skipped TAP check, lost F1 tuple,
broken nested include, obsolete pin, DIFF(n) verdict, repeat-baseline
instability, incomparable build, protected per-case loss, delivery-label
basename, orphan stem, excessive SQL depth) and the positive same-layout pure
byte-move control.

Runs offline, sub-second, with no global git identity required.
"""
from __future__ import annotations

import gzip
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
from typing import Any, Dict, List, Optional

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))


def _load_module(name: str, rel_path: str):
    path = os.path.join(ROOT, rel_path)
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def _gcov_record(
    data_file: str,
    src_file: str,
    funcs: List[Dict[str, Any]],
    lines: List[Dict[str, Any]],
) -> str:
    rec = {
        'format_version': '2',
        'data_file': data_file,
        'files': [{
            'file': src_file,
            'functions': funcs,
            'lines': lines,
        }],
    }
    return json.dumps(rec, separators=(',', ':'))


def _git(repo: str, *args: str) -> str:
    res = subprocess.run(['git', '-C', repo, *args], capture_output=True, text=True, check=True)
    return res.stdout.strip()


def _commit(repo: str, files: Dict[str, Optional[str]], msg: str) -> str:
    for rel, content in files.items():
        full = os.path.join(repo, rel)
        if content is None:
            if os.path.exists(full):
                os.remove(full)
        else:
            os.makedirs(os.path.dirname(full), exist_ok=True)
            with open(full, 'w', encoding='utf-8') as fh:
                fh.write(content)
    _git(repo, 'add', '-A')
    _git(
        repo,
        '-c', 'user.name=Test User',
        '-c', 'user.email=test@example.com',
        'commit', '-q', '--allow-empty', '-m', msg,
    )
    return _git(repo, 'rev-parse', 'HEAD')


def main() -> int:
    ce = _load_module('coverage_equivalence', 'scripts/ci/coverage-equivalence.py')
    cl = _load_module('case_ledger', 'scripts/ci/case-ledger.py')
    eo = _load_module('expected_oracle', 'scripts/check/expected-oracle.py')
    th = _load_module('test_hygiene', 'scripts/check/test-hygiene.py')

    failures: List[str] = []

    def check(name: str, cond: bool, detail: str = '') -> None:
        if not cond:
            failures.append(f'FAIL [{name}]: {detail}')

    # 1. Golden negative: missing gcov edge (including header line with absent function_name)
    old_jsonl = [
        _gcov_record(
            'src/agg/plan_id.gcda',
            'src/agg/plan_id.c',
            [{'name': 'eval_width', 'execution_count': 3}],
            [
                {'line_number': 42, 'count': 3, 'function_name': 'eval_width', 'branches': [
                    {'count': 2, 'source_block_id': 1, 'destination_block_id': 2},
                    {'count': 1, 'source_block_id': 1, 'destination_block_id': 3},
                ]},
            ],
        ),
        _gcov_record(
            'src/agg/plan_id.gcda',
            'src/agg/planning.h',
            [],
            [
                {'line_number': 15, 'count': 1, 'branches': [
                    {'count': 1, 'source_block_id': 4, 'destination_block_id': 5},
                ]},
            ],
        ),
    ]
    new_jsonl_missing_edge = [
        _gcov_record(
            'src/agg/plan_id.gcda',
            'src/agg/plan_id.c',
            [{'name': 'eval_width', 'execution_count': 3}],
            [
                {'line_number': 42, 'count': 3, 'function_name': 'eval_width', 'branches': [
                    {'count': 3, 'source_block_id': 1, 'destination_block_id': 2},
                    {'count': 0, 'source_block_id': 1, 'destination_block_id': 3},
                ]},
            ],
        ),
        _gcov_record(
            'src/agg/plan_id.gcda',
            'src/agg/planning.h',
            [],
            [
                {'line_number': 15, 'count': 1, 'branches': [
                    {'count': 0, 'source_block_id': 4, 'destination_block_id': 5},
                ]},
            ],
        ),
    ]
    old_cov = ce.parse_gcov_jsonl(old_jsonl)
    new_cov = ce.parse_gcov_jsonl(new_jsonl_missing_edge)
    cmp_edge = ce.compare_coverage_sets(old_cov, new_cov)
    check(
        'missing_edge',
        cmp_edge['verdict'] == 'FAIL'
        and cmp_edge['counts']['edges']['missing_repeatable'] == 2
        and any('<absent>' in e for e in cmp_edge['repeatable_missing_sample']['edges']),
        f'got {cmp_edge}',
    )

    # 1b. Positive + negative: postgres/ and include/ paths are retained while system /usr/include/ is excluded
    pg_jsonl = [
        json.dumps({
            'format_version': '2',
            'current_working_directory': '/work/sift',
            'data_file': '/tmp/build/postgres/agg/plan.gcda',
            'files': [
                {
                    'file': 'postgres/agg/plan.c',
                    'functions': [{'name': 'pg_plan', 'execution_count': 2}],
                    'lines': [{'line_number': 10, 'count': 2, 'function_name': 'pg_plan', 'branches': [
                        {'count': 2, 'source_block_id': 1, 'destination_block_id': 2},
                    ]}],
                },
                {
                    'file': '/work/sift/include/core/cache.h',
                    'functions': [],
                    'lines': [{'line_number': 20, 'count': 1, 'branches': [
                        {'count': 1, 'source_block_id': 3, 'destination_block_id': 4},
                    ]}],
                },
                {
                    'file': '/usr/include/postgresql/18/server/c.h',
                    'functions': [{'name': 'sys_fn', 'execution_count': 5}],
                    'lines': [{'line_number': 99, 'count': 5, 'function_name': 'sys_fn', 'branches': [
                        {'count': 5, 'source_block_id': 7, 'destination_block_id': 8},
                    ]}],
                },
            ],
        }, separators=(',', ':')),
    ]
    pg_cov = ce.parse_gcov_jsonl(pg_jsonl)
    check(
        'postgres_and_include_retained_sys_excluded',
        ('postgres/agg/plan.c', 'pg_plan') in pg_cov['functions']
        and ('include/core/cache.h', 20) in pg_cov['lines']
        and all(e[0] == 'postgres/agg/plan.gcda' for e in pg_cov['edges'])
        and not any('postgresql' in f[0] or f[1] == 'sys_fn' for f in pg_cov['functions'])
        and not any('postgresql' in l[0] for l in pg_cov['lines']),
        f'got {pg_cov}',
    )

    # 2. Repeat-baseline instability -> PASS with unstable items reported
    rdelta = ce.compute_repeat_delta(old_cov, new_cov)
    cmp_instab = ce.compare_coverage_sets(old_cov, new_cov, repeat_delta=rdelta)
    check(
        'repeat_baseline_unstable_pass',
        cmp_instab['verdict'] == 'PASS'
        and cmp_instab['counts']['edges']['missing_unstable'] == 2
        and cmp_instab['counts']['edges']['missing_repeatable'] == 0,
        f'got {cmp_instab}',
    )

    # 3. Golden negative: protected per-case loss cannot be masked by group union
    other_cov = ce.parse_gcov_jsonl(old_jsonl)
    group_new = ce.union_coverage_sets([new_cov, other_cov])
    cmp_prot = ce.compare_coverage_sets(
        old_cov,
        group_new,
        protected_pairs=[('sql:agg/shape_widths', old_cov, new_cov)],
    )
    check(
        'protected_case_loss',
        cmp_prot['verdict'] == 'FAIL' and len(cmp_prot['protected_failures']) == 1,
        f'got {cmp_prot}',
    )

    # 4. Golden negative: NULL -> empty text
    sql_null = ' k | v\n---+--------\n 1 | <NULL>\n(1 row)\n'
    sql_empty = ' k | v\n---+---\n 1 |  \n(1 row)\n'
    cmp_null = ce.compare_psql_outputs(sql_null, sql_empty, ordered=True, null_marker='<NULL>')
    check(
        'null_to_empty',
        not cmp_null['ok'] and cmp_null['reason'] == 'null_vs_empty',
        f'got {cmp_null}',
    )

    # 5. Golden negative: swapped ordered rows (+ unordered bag duplicate check)
    sql_ord_a = ' k | v\n---+---\n 1 | a\n 2 | b\n(2 rows)\n'
    sql_ord_b = ' k | v\n---+---\n 2 | b\n 1 | a\n(2 rows)\n'
    cmp_swap_ord = ce.compare_psql_outputs(sql_ord_a, sql_ord_b, ordered=True)
    cmp_swap_bag = ce.compare_psql_outputs(sql_ord_a, sql_ord_b, ordered=False)
    sql_dup_a = ' k | v\n---+---\n 1 | a\n 1 | a\n(2 rows)\n'
    sql_dup_b = ' k | v\n---+---\n 1 | a\n 2 | b\n(2 rows)\n'
    cmp_dup_bag = ce.compare_psql_outputs(sql_dup_a, sql_dup_b, ordered=False)
    check('swapped_ordered_rows_fail', not cmp_swap_ord['ok'], f'got {cmp_swap_ord}')
    check('swapped_unordered_bag_ok', cmp_swap_bag['ok'], f'got {cmp_swap_bag}')
    check('duplicate_bag_mismatch_fail', not cmp_dup_bag['ok'], f'got {cmp_dup_bag}')

    # 6. Echo-only difference ignored when comparing returned records
    sql_echo_a = 'SELECT 1 AS a;\n a\n---\n 1\n(1 row)\n'
    sql_echo_b = '-- moved helper\nSELECT 1 AS a;\n a\n---\n 1\n(1 row)\n'
    cmp_echo = ce.compare_psql_outputs(sql_echo_a, sql_echo_b, ordered=True, ignore_echo=True)
    check('echo_separated_ok', cmp_echo['ok'] and cmp_echo['echo_changed'], f'got {cmp_echo}')

    # 7. Golden negative: skipped TAP check
    tap_old = '1..2\nok 1 - setup\nok 2 - verify parity\n'
    tap_new = '1..2\nok 1 - setup\nok 2 - verify parity # SKIP skipped in refactor\n'
    cmp_tap = ce.compare_tap_outputs(tap_old, tap_new)
    check(
        'skipped_tap_check',
        not cmp_tap['ok'] and any('tap_newly_skipped' in i for i in cmp_tap['issues']),
        f'got {cmp_tap}',
    )

    # 8. Golden negative: DIFF(n) verdict in expected-oracle.py
    diff_hits = list(eo.scan_text(' case | verdict\n------+---------\n q1   | DIFF(3)\n(1 row)\n'))
    check('diff_n_verdict', len(diff_hits) == 1 and 'DIFF(3)' in diff_hits[0][3], f'got {diff_hits}')

    # 9-14. Git fixture tests: same-layout move (PASS), duplicate/typo, lost F1 tuple,
    # broken nested include, obsolete pin, delivery-label basename, orphan stem, SQL depth,
    # and report-only vs enforce CLI with compressed witness.
    tmp_parent = '/dev/shm' if os.path.isdir('/dev/shm') else None
    with tempfile.TemporaryDirectory(dir=tmp_parent) as d:
        repo = os.path.join(d, 'repo')
        os.makedirs(repo)
        _git(repo, 'init', '-q')
        base = _commit(repo, {
            'src/agg/plan_id.c': 'int x(void) { return 1; }\n',
            'test/sql/agg/w.sql': 'SELECT 1;\nSELECT 2;\n',
            'test/expected/agg/w.out': ' ?column?\n----------\n        1\n(1 row)\n',
            'test/sql/agg/h_user.sql': '\\ir test/common/sql/agg/h.sql\n',
            'test/common/sql/agg/h.sql': 'SELECT 7;\n',
            'test/expected/agg/h_user.out': ' ?column?\n----------\n        7\n(1 row)\n',
            'scripts/ci/format1-skip.txt': '',
            'scripts/ci/smoke.txt': 'agg/w\n',
            'scripts/ci/focus-pins.tsv': 'src/agg/plan_id.c\tagg/w\n',
            'scripts/ci/regress-times.tsv': 'agg/w\t1.0\nagg/h_user\t1.0\n',
            'scripts/build/testing-regress.mk': 'TESTING_REGRESS =\n',
        }, 'base')

        # Positive: same-layout pure byte move passes
        head_move = _commit(repo, {
            'test/sql/agg/w.sql': None,
            'test/expected/agg/w.out': None,
            'test/sql/agg/w_moved.sql': 'SELECT 1;\nSELECT 2;\n',
            'test/expected/agg/w_moved.out': ' ?column?\n----------\n        1\n(1 row)\n',
            'scripts/ci/smoke.txt': 'agg/w_moved\n',
            'scripts/ci/focus-pins.tsv': 'src/agg/plan_id.c\tagg/w_moved\n',
            'scripts/ci/regress-times.tsv': 'agg/w_moved\t1.0\nagg/h_user\t1.0\n',
        }, 'same-layout move')
        led_move = cl.build_ledger(repo, base, head_move)
        check(
            'same_layout_move_passes',
            not led_move['errors']
            and len(led_move['exact_moves']) == 1
            and ce.can_reuse_exact_move(
                led_move['old_cases']['sql:agg/w'],
                led_move['new_cases']['sql:agg/w_moved'],
                oracle_ok=True,
                meta_errors=[],
            ),
            f'errors={led_move["errors"]} moves={led_move["exact_moves"]}',
        )

        # Negative: duplicate & typo in ledger mapping
        led_dup = cl.build_ledger(repo, base, head_move, explicit_mappings=[
            {'old_case': 'sql:agg/w', 'old_ordinal': 1, 'variant': 'f2:default', 'new_case': 'sql:agg/w_moved', 'new_ordinal': 1},
            {'old_case': 'sql:agg/w', 'old_ordinal': 1, 'variant': 'f2:default', 'new_case': 'sql:agg/w_moved', 'new_ordinal': 1},
            {'old_case': 'sql:agg/typo', 'new_case': 'sql:agg/w_moved'},
        ])
        check(
            'duplicate_and_typo_mapping',
            any('duplicate mapping' in e for e in led_dup['errors'])
            and any('typo' in e for e in led_dup['errors']),
            f'errors={led_dup["errors"]}',
        )

        # Negative: lost F1 tuple
        head_lost_f1 = _commit(repo, {
            'scripts/ci/format1-skip.txt': 'installcheck-agg/w_moved\n',
        }, 'lost f1')
        led_f1 = cl.build_ledger(repo, head_move, head_lost_f1)
        check(
            'lost_f1_tuple',
            any('lost_variant_tuple' in e for e in led_f1['errors']),
            f'errors={led_f1["errors"]}',
        )

        # Negative: broken nested include, obsolete pin, orphan stem, excessive SQL depth, delivery label
        head_bad = _commit(repo, {
            'test/common/sql/agg/h.sql': '\\ir missing_nested.sql\n',
            'scripts/ci/focus-pins.tsv': 'src/agg/plan_id.c\tagg/obsolete_pin\n',
            'test/expected/agg/orphan_stem.out': 'ok\n',
            'test/sql/a/b/c/d/too_deep.sql': 'SELECT 1;\n',
            'test/sql/agg/w10_delivery_label.sql': 'SELECT 1;\n',
        }, 'hygiene failures')
        h_errs, _ = th.run(repo, strict=False, base_ref=head_move)
        check('broken_nested_include', any('missing_nested.sql' in e for e in h_errs), f'h_errs={h_errs}')
        check('obsolete_pin', any('agg/obsolete_pin' in e for e in h_errs), f'h_errs={h_errs}')
        check('orphan_stem', any('orphan_stem.out' in e for e in h_errs), f'h_errs={h_errs}')
        check('excessive_sql_depth', any('too_deep.sql' in e for e in h_errs), f'h_errs={h_errs}')
        check('delivery_label_basename', any('w10_delivery_label.sql' in e for e in h_errs), f'h_errs={h_errs}')

        # Negative + CLI: report-only exits 0 and writes compressed witness; --enforce exits 1
        old_dir = os.path.join(d, 'old_prof')
        new_dir = os.path.join(d, 'new_prof')
        witness_dir = os.path.join(d, 'witness')
        os.makedirs(os.path.join(old_dir, 'profiles/agg'))
        os.makedirs(os.path.join(new_dir, 'profiles/agg'))
        meta = {'pg_version': 'PostgreSQL 18.7', 'gcov_version': 'gcov 16.2.1', 'gcno_count': 10}
        with open(os.path.join(old_dir, 'meta.json'), 'w', encoding='utf-8') as fh:
            json.dump(meta, fh)
        with open(os.path.join(new_dir, 'meta.json'), 'w', encoding='utf-8') as fh:
            json.dump(meta, fh)
        with open(os.path.join(old_dir, 'profiles/agg/w.jsonl'), 'w', encoding='utf-8') as fh:
            fh.write('\n'.join(old_jsonl) + '\n')
        with open(os.path.join(new_dir, 'profiles/agg/w.jsonl'), 'w', encoding='utf-8') as fh:
            fh.write('\n'.join(new_jsonl_missing_edge) + '\n')

        ce_script = os.path.join(ROOT, 'scripts/ci/coverage-equivalence.py')
        r_rep = subprocess.run(
            [sys.executable, '-I', ce_script, 'compare-profiles',
             '--old-dir', old_dir, '--new-dir', new_dir,
             '--old-tests', 'agg/w', '--new-tests', 'agg/w',
             '--witness-dir', witness_dir, '--witness-name', 'neg_missing_edge'],
            capture_output=True, text=True, check=False,
        )
        wfile = os.path.join(witness_dir, 'neg_missing_edge.json.gz')
        check(
            'report_only_cli_and_witness',
            r_rep.returncode == 0 and os.path.isfile(wfile),
            f'rc={r_rep.returncode} stderr={r_rep.stderr}',
        )
        if os.path.isfile(wfile):
            wdata = json.loads(gzip.open(wfile, 'rt', encoding='utf-8').read())
            check('witness_verdict_fail', wdata['result']['verdict'] == 'FAIL', f'wdata={wdata}')

        r_enf = subprocess.run(
            [sys.executable, '-I', ce_script, 'compare-profiles',
             '--old-dir', old_dir, '--new-dir', new_dir,
             '--old-tests', 'agg/w', '--new-tests', 'agg/w', '--enforce'],
            capture_output=True, text=True, check=False,
        )
        check(
            'enforce_cli_fails',
            r_enf.returncode == 1 and '::warning::' not in r_enf.stderr,
            f'rc={r_enf.returncode} stderr={r_enf.stderr}',
        )

        # Repeat-baseline CLI semantics under --enforce:
        # base_b drops only the header edge (simulating a base-unstable edge);
        # stable .c edge remains in both baseline runs.
        jsonl_header_only_missing = [
            _gcov_record(
                'src/agg/plan_id.gcda',
                'src/agg/plan_id.c',
                [{'name': 'eval_width', 'execution_count': 3}],
                [
                    {'line_number': 42, 'count': 3, 'function_name': 'eval_width', 'branches': [
                        {'count': 2, 'source_block_id': 1, 'destination_block_id': 2},
                        {'count': 1, 'source_block_id': 1, 'destination_block_id': 3},
                    ]},
                ],
            ),
            _gcov_record(
                'src/agg/plan_id.gcda',
                'src/agg/planning.h',
                [],
                [
                    {'line_number': 15, 'count': 1, 'branches': [
                        {'count': 0, 'source_block_id': 4, 'destination_block_id': 5},
                    ]},
                ],
            ),
        ]
        old_dir_b = os.path.join(d, 'old_prof_b')
        new_dir_unst = os.path.join(d, 'new_prof_unst')
        os.makedirs(os.path.join(old_dir_b, 'profiles/agg'))
        os.makedirs(os.path.join(new_dir_unst, 'profiles/agg'))
        with open(os.path.join(old_dir_b, 'meta.json'), 'w', encoding='utf-8') as fh:
            json.dump(meta, fh)
        with open(os.path.join(new_dir_unst, 'meta.json'), 'w', encoding='utf-8') as fh:
            json.dump(meta, fh)
        with open(os.path.join(old_dir_b, 'profiles/agg/w.jsonl'), 'w', encoding='utf-8') as fh:
            fh.write('\n'.join(jsonl_header_only_missing) + '\n')
        with open(os.path.join(new_dir_unst, 'profiles/agg/w.jsonl'), 'w', encoding='utf-8') as fh:
            fh.write('\n'.join(jsonl_header_only_missing) + '\n')

        # 1) Base-unstable-only gap (file baselines) -> exit 0 + GitHub ::warning naming the edge
        r_unst_file = subprocess.run(
            [sys.executable, '-I', ce_script, 'compare-profiles',
             '--old-dir', old_dir, '--new-dir', new_dir_unst,
             '--old-tests', 'agg/w', '--new-tests', 'agg/w',
             '--baseline-a', os.path.join(old_dir, 'profiles/agg/w.jsonl'),
             '--baseline-b', os.path.join(old_dir_b, 'profiles/agg/w.jsonl'),
             '--enforce'],
            capture_output=True, text=True, check=False,
        )
        unst_file_json = json.loads(r_unst_file.stdout) if r_unst_file.stdout.strip().startswith('{') else {}
        check(
            'enforce_unstable_only_warns_file',
            r_unst_file.returncode == 0
            and unst_file_json.get('result', {}).get('verdict') == 'PASS'
            and '::warning::' in r_unst_file.stderr
            and 'src/agg/planning.h:15' in r_unst_file.stderr,
            f'rc={r_unst_file.returncode} stderr={r_unst_file.stderr!r}',
        )

        # 2) Base-unstable-only gap (directory baselines) -> exit 0 + GitHub ::warning naming the edge
        r_unst_dir = subprocess.run(
            [sys.executable, '-I', ce_script, 'compare-profiles',
             '--old-dir', old_dir, '--new-dir', new_dir_unst,
             '--old-tests', 'agg/w', '--new-tests', 'agg/w',
             '--baseline-a', old_dir, '--baseline-b', old_dir_b,
             '--enforce'],
            capture_output=True, text=True, check=False,
        )
        unst_dir_json = json.loads(r_unst_dir.stdout) if r_unst_dir.stdout.strip().startswith('{') else {}
        check(
            'enforce_unstable_only_warns_dir',
            r_unst_dir.returncode == 0
            and unst_dir_json.get('result', {}).get('verdict') == 'PASS'
            and '::warning::' in r_unst_dir.stderr
            and 'src/agg/planning.h:15' in r_unst_dir.stderr,
            f'rc={r_unst_dir.returncode} stderr={r_unst_dir.stderr!r}',
        )

        # 3) Stable loss alongside unstable edge -> exit 1 (FAIL, no warning)
        r_stable = subprocess.run(
            [sys.executable, '-I', ce_script, 'compare-profiles',
             '--old-dir', old_dir, '--new-dir', new_dir,
             '--old-tests', 'agg/w', '--new-tests', 'agg/w',
             '--baseline-a', old_dir, '--baseline-b', old_dir_b,
             '--enforce'],
            capture_output=True, text=True, check=False,
        )
        stable_json = json.loads(r_stable.stdout) if r_stable.stdout.strip().startswith('{') else {}
        check(
            'enforce_stable_loss_with_baselines_fails',
            r_stable.returncode == 1
            and stable_json.get('result', {}).get('verdict') == 'FAIL'
            and stable_json.get('result', {}).get('counts', {}).get('edges', {}).get('missing_repeatable') == 1
            and stable_json.get('result', {}).get('repeatable_missing_old_tests') == ['agg/w']
            and '::warning::' not in r_stable.stderr,
            f'rc={r_stable.returncode} stderr={r_stable.stderr!r}',
        )

        # 3b) --baseline-pair on new (new_b hits the edge missing in new_a) -> PASS (exit 0 + warning)
        r_new_pair = subprocess.run(
            [sys.executable, '-I', ce_script, 'compare-profiles',
             '--old-dir', old_dir, '--new-dir', new_dir,
             '--old-tests', 'agg/w', '--new-tests', 'agg/w',
             '--baseline-a', old_dir, '--baseline-b', old_dir_b,
             '--baseline-pair', new_dir, old_dir,
             '--enforce'],
            capture_output=True, text=True, check=False,
        )
        new_pair_json = json.loads(r_new_pair.stdout) if r_new_pair.stdout.strip().startswith('{') else {}
        check(
            'enforce_new_baseline_pair_unstable',
            r_new_pair.returncode == 0
            and new_pair_json.get('result', {}).get('verdict') == 'PASS'
            and '::warning::' in r_new_pair.stderr,
            f'rc={r_new_pair.returncode} stderr={r_new_pair.stderr!r}',
        )

        # 4) PASS with baselines -> exit 0, no warning
        r_pass = subprocess.run(
            [sys.executable, '-I', ce_script, 'compare-profiles',
             '--old-dir', old_dir, '--new-dir', old_dir,
             '--old-tests', 'agg/w', '--new-tests', 'agg/w',
             '--baseline-a', old_dir, '--baseline-b', old_dir_b,
             '--enforce'],
            capture_output=True, text=True, check=False,
        )
        check(
            'enforce_pass_with_baselines_no_warning',
            r_pass.returncode == 0 and '::warning::' not in r_pass.stderr,
            f'rc={r_pass.returncode} stderr={r_pass.stderr!r}',
        )

        # Negative: incomparable build metadata
        meta_bad = dict(meta, gcov_version='gcov 15.0.0')
        with open(os.path.join(new_dir, 'meta.json'), 'w', encoding='utf-8') as fh:
            json.dump(meta_bad, fh)
        r_inc = subprocess.run(
            [sys.executable, '-I', ce_script, 'compare-profiles',
             '--old-dir', old_dir, '--new-dir', new_dir,
             '--old-tests', 'agg/w', '--new-tests', 'agg/w', '--enforce'],
            capture_output=True, text=True, check=False,
        )
        check(
            'incomparable_build_fails',
            r_inc.returncode == 1 and 'incomparable_gcov_version' in r_inc.stdout,
            f'rc={r_inc.returncode} out={r_inc.stdout}',
        )

        # Positive: long witness name stays within filesystem NAME_MAX
        long_wpath = ce.write_witness(witness_dir, 'f2_' + '_'.join(f'agg/test_case_{i:03d}' for i in range(40)), {'ok': True})
        check(
            'long_witness_name_bounded',
            os.path.isfile(long_wpath) and len(os.path.basename(long_wpath)) <= 200,
            f'path={long_wpath}',
        )

        # Accepted-drops ledger: matched, stale, out-of-range, and unrelated old_test
        with open(os.path.join(new_dir, 'meta.json'), 'w', encoding='utf-8') as fh:
            json.dump(meta, fh)
        ledger_base = base
        ledger_drop = _commit(repo, {'src/agg/plan_id.c': 'int x(void) { return 2; }\n'}, 'intentional drop')
        ledger_path = os.path.join(d, 'accepted.tsv')

        # 1) Matched ledger row flips FAIL -> PASS
        with open(ledger_path, 'w', encoding='utf-8') as fh:
            fh.write('# format\told_test\titem\tcommit\treason\n')
            fh.write(f'f2\tagg/w\tsrc/agg/plan_id.c:42\t{ledger_drop}\tintentional line drop\n')
            fh.write(f'f2\tagg/w\tsrc/agg/planning.h:15\t{ledger_drop}\tintentional header drop\n')
            fh.write(f'f2\tagg/other_test\tsrc/agg/other.c:10\t{ledger_drop}\tunrelated test\n')
        r_led_ok = subprocess.run(
            [sys.executable, '-I', ce_script, 'compare-profiles',
             '--old-dir', old_dir, '--new-dir', new_dir,
             '--old-tests', 'agg/w', '--new-tests', 'agg/w',
             '--accepted-ledger', ledger_path,
             '--base', ledger_base, '--repo', repo, '--enforce'],
            capture_output=True, text=True, check=False,
        )
        led_ok_json = json.loads(r_led_ok.stdout) if r_led_ok.stdout.strip().startswith('{') else {}
        check(
            'ledger_matched_passes',
            r_led_ok.returncode == 0
            and led_ok_json.get('result', {}).get('verdict') == 'PASS'
            and led_ok_json.get('result', {}).get('counts', {}).get('edges', {}).get('missing_repeatable') == 0
            and led_ok_json.get('result', {}).get('counts', {}).get('edges', {}).get('missing_accepted') == 2
            and not led_ok_json.get('result', {}).get('stale_ledger_rows')
            and not led_ok_json.get('result', {}).get('out_of_range_ledger_rows'),
            f'rc={r_led_ok.returncode} res={led_ok_json.get("result")}',
        )

        # 2) Stale ledger row (matches nothing) -> FAIL
        with open(ledger_path, 'w', encoding='utf-8') as fh:
            fh.write(f'f2\tagg/w\tsrc/agg/plan_id.c:42\t{ledger_drop}\tmatched\n')
            fh.write(f'f2\tagg/w\tsrc/agg/planning.h:15\t{ledger_drop}\tmatched\n')
            fh.write(f'f2\tagg/w\tsrc/agg/plan_id.c:999\t{ledger_drop}\tstale item\n')
        r_led_stale = subprocess.run(
            [sys.executable, '-I', ce_script, 'compare-profiles',
             '--old-dir', old_dir, '--new-dir', new_dir,
             '--old-tests', 'agg/w', '--new-tests', 'agg/w',
             '--accepted-ledger', ledger_path,
             '--base', ledger_base, '--repo', repo, '--enforce'],
            capture_output=True, text=True, check=False,
        )
        led_stale_json = json.loads(r_led_stale.stdout) if r_led_stale.stdout.strip().startswith('{') else {}
        check(
            'ledger_stale_fails',
            r_led_stale.returncode == 1
            and led_stale_json.get('result', {}).get('verdict') == 'FAIL'
            and len(led_stale_json.get('result', {}).get('stale_ledger_rows', [])) == 1,
            f'rc={r_led_stale.returncode} res={led_stale_json.get("result")}',
        )

        # 3) Pre-base ledger rows (commit at or strictly before base) -> PASS (inert)
        adv_base = _commit(repo, {'src/agg/plan_id.c': 'int a(void) { return 1; }\n'}, 'advance base')
        adv_drop = _commit(repo, {'src/agg/planning.h': 'int b(void) { return 2; }\n'}, 'after base')
        with open(ledger_path, 'w', encoding='utf-8') as fh:
            fh.write(f'f2\tagg/w\tsrc/agg/plan_id.c:42\t{adv_drop}\tin range\n')
            fh.write(f'f2\tagg/w\tsrc/agg/planning.h:15\t{adv_drop}\tin range\n')
            fh.write(f'f2\tagg/w\tsrc/agg/old.c:10\t{adv_base}\tat base\n')
            fh.write(f'f2\tagg/w\tsrc/agg/older.c:20\t{ledger_base}\tbefore base\n')
        r_led_pre = subprocess.run(
            [sys.executable, '-I', ce_script, 'compare-profiles',
             '--old-dir', old_dir, '--new-dir', new_dir,
             '--old-tests', 'agg/w', '--new-tests', 'agg/w',
             '--accepted-ledger', ledger_path,
             '--base', adv_base, '--repo', repo, '--enforce'],
            capture_output=True, text=True, check=False,
        )
        led_pre_json = json.loads(r_led_pre.stdout) if r_led_pre.stdout.strip().startswith('{') else {}
        check(
            'ledger_pre_base_inert_passes',
            r_led_pre.returncode == 0
            and led_pre_json.get('result', {}).get('verdict') == 'PASS'
            and len(led_pre_json.get('result', {}).get('pre_base_ledger_rows', [])) == 2
            and not led_pre_json.get('result', {}).get('stale_ledger_rows')
            and not led_pre_json.get('result', {}).get('out_of_range_ledger_rows'),
            f'rc={r_led_pre.returncode} res={led_pre_json.get("result")}',
        )

        # 4) Off-history ledger row (commit not an ancestor of HEAD) -> FAIL
        off_history = 'deadbeef' * 5
        with open(ledger_path, 'w', encoding='utf-8') as fh:
            fh.write(f'f2\tagg/w\tsrc/agg/plan_id.c:42\t{off_history}\toff history\n')
            fh.write(f'f2\tagg/w\tsrc/agg/planning.h:15\t{ledger_drop}\tin range\n')
        r_led_oor = subprocess.run(
            [sys.executable, '-I', ce_script, 'compare-profiles',
             '--old-dir', old_dir, '--new-dir', new_dir,
             '--old-tests', 'agg/w', '--new-tests', 'agg/w',
             '--accepted-ledger', ledger_path,
             '--base', ledger_base, '--repo', repo, '--enforce'],
            capture_output=True, text=True, check=False,
        )
        led_oor_json = json.loads(r_led_oor.stdout) if r_led_oor.stdout.strip().startswith('{') else {}
        check(
            'ledger_off_history_fails',
            r_led_oor.returncode == 1
            and led_oor_json.get('result', {}).get('verdict') == 'FAIL'
            and len(led_oor_json.get('result', {}).get('out_of_range_ledger_rows', [])) == 1,
            f'rc={r_led_oor.returncode} res={led_oor_json.get("result")}',
        )

    if failures:
        for f in failures:
            print(f, file=sys.stderr)
        return 1
    print('coverage-equivalence: golden selftest ok (30 checks)')
    return 0


if __name__ == '__main__':
    sys.exit(main())
