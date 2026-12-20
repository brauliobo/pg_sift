#!/usr/bin/env python3
"""Coverage-equivalence comparator for test consolidation proofs (report-only by default).

Implements:
  - Native SQL (psql) and TAP observation parsing and strict comparison
    (separating echo from typed ordered/bag rows, NULL vs empty text,
    diagnostics, EXPLAIN properties, and TAP skips/TODOs).
  - Gcov JSON v2 parsing (via scripts/ci/focus-gen.sh --raw-profile) preserving
    all positive functions, (source, line) hits, and
    (object, source, function-or-absent, line, from-block, to-block, ordinal)
    taken branch edges including headers, load, and hot paths.
  - Set-difference verdicts (old union minus new union) with repeat-baseline
    instability classification (FAIL vs INCONCLUSIVE vs PASS), exact byte-move
    fast path, and compressed private witness archives.

Usage:
  scripts/ci/coverage-equivalence.py compare-profiles --old-dir D1 --new-dir D2 ...
  scripts/ci/coverage-equivalence.py measure --repo DIR --out-dir DIR --cache-dir DIR --tmp-dir DIR TEST...
  scripts/ci/coverage-equivalence.py compare-sql-outputs --old F1 --new F2 [--unordered]
  scripts/ci/coverage-equivalence.py compare-tap-outputs --old F1 --new F2
"""
from __future__ import annotations

import argparse
import collections
import gzip
import hashlib
import json
import os
import re
import subprocess
import sys
from typing import Any, Dict, Iterable, List, Optional, Set, Tuple

SEP_RE = re.compile(r'^-+(\+-+)*$')
ROW_END_RE = re.compile(r'^\((\d+) rows?\)$')
RECORD_RE = re.compile(r'^-\[ RECORD (\d+) \]-+')
DIAG_RE = re.compile(r'^(ERROR|WARNING|NOTICE|DETAIL|HINT|CONTEXT|STATEMENT):\s*(.*)$')
SQLSTATE_RE = re.compile(r'\b([0-9A-Z]{5})\b')
PROVIDER_RE = re.compile(r'Custom Scan \(([^)]+)\)')
TAP_PLAN_RE = re.compile(r'^(\d+)\.\.(\d+)(?:\s*#\s*(.*))?$')
TAP_LINE_RE = re.compile(r'^(ok|not ok)(?:\s+(\d+))?(?:\s+-\s*|\s+)?(.*)$')
TAP_DIRECTIVE_RE = re.compile(r'#\s*(SKIP|TODO)\b\s*(.*)$', re.I)

ABSENT_FUNC = '<absent>'


def _sha256_str(text: str) -> str:
    return hashlib.sha256(text.encode('utf-8')).hexdigest()


def encode_cell(value: Optional[str], col_type: str = 'text') -> str:
    """Canonical encoding distinguishing NULL from empty text with explicit length."""
    if value is None:
        return f'N:{col_type}'
    return f'V:{col_type}:{len(value)}:{value}'


def encode_row(cells: List[Optional[str]], col_types: Optional[List[str]] = None) -> str:
    types = col_types or ['text'] * len(cells)
    return '|'.join(encode_cell(v, t) for v, t in zip(cells, types))


def compare_typed_rows(
    old_rows: List[List[Optional[str]]],
    new_rows: List[List[Optional[str]]],
    ordered: bool = True,
    columns: Optional[List[str]] = None,
    col_types: Optional[List[str]] = None,
) -> Dict[str, Any]:
    """Compare two tables of typed rows (None = NULL, '' = empty string).

    Ordered mode requires exact row-by-row equality. Unordered mode compares
    duplicate-preserving multisets (bags). Reports the first differing record.
    """
    old_enc = [encode_row(r, col_types) for r in old_rows]
    new_enc = [encode_row(r, col_types) for r in new_rows]
    if ordered:
        if old_enc == new_enc:
            return {
                'ok': True,
                'ordered': True,
                'row_count': len(old_rows),
                'sha256': _sha256_str('\n'.join(old_enc)),
            }
        limit = min(len(old_rows), len(new_rows))
        for idx in range(limit):
            if old_enc[idx] != new_enc[idx]:
                old_r, new_r = old_rows[idx], new_rows[idx]
                diff_col = None
                for cidx in range(max(len(old_r), len(new_r))):
                    ov = old_r[cidx] if cidx < len(old_r) else '<missing>'
                    nv = new_r[cidx] if cidx < len(new_r) else '<missing>'
                    if ov != nv:
                        cname = columns[cidx] if columns and cidx < len(columns) else f'col{cidx}'
                        reason = 'null_vs_empty' if (ov is None and nv == '') or (ov == '' and nv is None) else 'value_mismatch'
                        diff_col = {
                            'column': cname,
                            'old': None if ov is None else str(ov),
                            'new': None if nv is None else str(nv),
                            'reason': reason,
                        }
                        break
                return {
                    'ok': False,
                    'ordered': True,
                    'reason': diff_col['reason'] if diff_col else 'row_order_or_value_mismatch',
                    'first_diff': {
                        'row_index': idx,
                        'old_row': old_r,
                        'new_row': new_r,
                        'detail': diff_col,
                    },
                }
        return {
            'ok': False,
            'ordered': True,
            'reason': 'row_count_mismatch',
            'first_diff': {
                'row_index': limit,
                'old_count': len(old_rows),
                'new_count': len(new_rows),
            },
        }

    # Unordered: duplicate-preserving bag comparison
    old_bag = collections.Counter(old_enc)
    new_bag = collections.Counter(new_enc)
    if old_bag == new_bag:
        canon = '\n'.join(sorted(old_enc))
        return {
            'ok': True,
            'ordered': False,
            'row_count': len(old_rows),
            'sha256': _sha256_str(canon),
        }
    for key in sorted(set(old_bag) | set(new_bag)):
        if old_bag[key] != new_bag[key]:
            return {
                'ok': False,
                'ordered': False,
                'reason': 'bag_multiplicity_mismatch',
                'first_diff': {
                    'encoded_row': key,
                    'old_count': old_bag[key],
                    'new_count': new_bag[key],
                },
            }
    return {'ok': False, 'ordered': False, 'reason': 'bag_mismatch'}


def _decode_psql_cell(raw: str, null_marker: Optional[str]) -> Optional[str]:
    stripped = raw.strip()
    if null_marker is not None and stripped == null_marker:
        return None
    return stripped


def parse_psql_output(text: str, null_marker: Optional[str] = '<NULL>') -> Dict[str, Any]:
    """Parse psql output into separated echo lines and returned observation records."""
    lines = text.splitlines()
    echo_lines: List[str] = []
    records: List[Dict[str, Any]] = []
    i = 0
    n = len(lines)

    while i < n:
        line = lines[i]
        # 1. Expanded record (\x on)
        m_rec = RECORD_RE.match(line)
        if m_rec:
            rec_rows: List[List[Optional[str]]] = []
            cols: List[str] = []
            while i < n and RECORD_RE.match(lines[i]):
                i += 1
                row_map: List[Tuple[str, Optional[str]]] = []
                while i < n and lines[i].strip() and not RECORD_RE.match(lines[i]):
                    if '|' in lines[i]:
                        k, _, v = lines[i].partition('|')
                        row_map.append((k.strip(), _decode_psql_cell(v, null_marker)))
                    i += 1
                if not cols:
                    cols = [k for k, _ in row_map]
                rec_rows.append([v for _, v in row_map])
                while i < n and not lines[i].strip():
                    i += 1
            records.append({'kind': 'table', 'expanded': True, 'columns': cols, 'rows': rec_rows})
            continue

        # 2. Standard tabular output
        if i + 1 < n and SEP_RE.match(lines[i + 1]) and lines[i + 1] != '--' and line.strip():
            cols = [c.strip() for c in line.split('|')]
            i += 2
            rows: List[List[Optional[str]]] = []
            while i < n:
                m_end = ROW_END_RE.match(lines[i].strip())
                if m_end:
                    i += 1
                    break
                if not lines[i].strip():
                    i += 1
                    break
                cells = [_decode_psql_cell(c, null_marker) for c in lines[i].split('|')]
                rows.append(cells)
                i += 1
            if cols == ['QUERY PLAN']:
                plan_lines = [r[0] or '' for r in rows if r]
                providers = [pm.group(1) for pl in plan_lines for pm in PROVIDER_RE.finditer(pl)]
                records.append({
                    'kind': 'explain',
                    'columns': cols,
                    'rows': rows,
                    'providers': providers,
                })
            else:
                records.append({'kind': 'table', 'expanded': False, 'columns': cols, 'rows': rows})
            continue

        # 3. Diagnostics (ERROR / WARNING / NOTICE / DETAIL / HINT / CONTEXT)
        m_diag = DIAG_RE.match(line)
        if m_diag:
            level, msg = m_diag.group(1), m_diag.group(2).strip()
            records.append({'kind': 'diagnostic', 'level': level, 'message': msg})
            i += 1
            continue

        # 4. Echoed SQL / comments / command tags
        if line.strip():
            echo_lines.append(line)
        i += 1

    return {'echo': echo_lines, 'records': records}


def compare_psql_outputs(
    old_text: str,
    new_text: str,
    ordered: bool = True,
    ignore_echo: bool = True,
    null_marker: Optional[str] = '<NULL>',
) -> Dict[str, Any]:
    """Compare two psql outputs, separating echoes from returned records."""
    old_p = parse_psql_output(old_text, null_marker=null_marker)
    new_p = parse_psql_output(new_text, null_marker=null_marker)
    echo_changed = old_p['echo'] != new_p['echo']
    old_recs = old_p['records']
    new_recs = new_p['records']

    if not ignore_echo and echo_changed:
        return {
            'ok': False,
            'echo_changed': True,
            'reason': 'echo_mismatch',
            'first_diff': {'old_echo_lines': len(old_p['echo']), 'new_echo_lines': len(new_p['echo'])},
        }

    limit = min(len(old_recs), len(new_recs))
    for idx in range(limit):
        o, n = old_recs[idx], new_recs[idx]
        if o['kind'] != n['kind']:
            return {
                'ok': False,
                'echo_changed': echo_changed,
                'reason': 'record_kind_mismatch',
                'first_diff': {'record_index': idx, 'old_kind': o['kind'], 'new_kind': n['kind']},
            }
        if o['kind'] == 'diagnostic':
            if o['level'] != n['level'] or o['message'] != n['message']:
                return {
                    'ok': False,
                    'echo_changed': echo_changed,
                    'reason': 'diagnostic_mismatch',
                    'first_diff': {'record_index': idx, 'old': o, 'new': n},
                }
        elif o['kind'] in ('table', 'explain'):
            if o['columns'] != n['columns']:
                return {
                    'ok': False,
                    'echo_changed': echo_changed,
                    'reason': 'column_header_mismatch',
                    'first_diff': {'record_index': idx, 'old_columns': o['columns'], 'new_columns': n['columns']},
                }
            cmp = compare_typed_rows(o['rows'], n['rows'], ordered=ordered, columns=o['columns'])
            if not cmp['ok']:
                return {
                    'ok': False,
                    'echo_changed': echo_changed,
                    'reason': cmp['reason'],
                    'first_diff': {'record_index': idx, **cmp.get('first_diff', {})},
                }

    if len(old_recs) != len(new_recs):
        return {
            'ok': False,
            'echo_changed': echo_changed,
            'reason': 'record_count_mismatch',
            'first_diff': {'record_index': limit, 'old_records': len(old_recs), 'new_records': len(new_recs)},
        }

    return {
        'ok': True,
        'echo_changed': echo_changed,
        'record_count': len(old_recs),
        'old_sha256': _sha256_str(old_text),
        'new_sha256': _sha256_str(new_text),
    }


def parse_tap_output(text: str) -> Dict[str, Any]:
    """Parse TAP test output into plan, assertions, skips, TODOs, and failures."""
    plan_count: Optional[int] = None
    cases: List[Dict[str, Any]] = []
    bail_out: Optional[str] = None

    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith('#'):
            continue
        if line.startswith('Bail out!'):
            bail_out = line
            continue
        mp = TAP_PLAN_RE.match(line)
        if mp:
            plan_count = int(mp.group(2))
            continue
        ml = TAP_LINE_RE.match(line)
        if ml:
            status = ml.group(1)
            num = int(ml.group(2)) if ml.group(2) else (len(cases) + 1)
            rest = ml.group(3).strip()
            directive = None
            reason = ''
            md = TAP_DIRECTIVE_RE.search(rest)
            if md:
                directive = md.group(1).upper()
                reason = md.group(2).strip()
                desc = rest[:md.start()].strip()
            else:
                desc = rest
            cases.append({
                'number': num,
                'ok': status == 'ok',
                'description': desc,
                'directive': directive,
                'reason': reason,
            })

    return {'plan': plan_count, 'cases': cases, 'bail_out': bail_out}


def compare_tap_outputs(old_text: str, new_text: str) -> Dict[str, Any]:
    """Compare old and new TAP outputs; reject failures, lost checks, and newly skipped checks."""
    old_t = parse_tap_output(old_text)
    new_t = parse_tap_output(new_text)
    issues: List[str] = []

    if new_t['bail_out']:
        issues.append(f"tap_bail_out: new run bailed out ({new_t['bail_out']})")
    if new_t['plan'] is not None and len(new_t['cases']) != new_t['plan']:
        issues.append(f"tap_plan_mismatch: planned {new_t['plan']} cases, executed {len(new_t['cases'])}")
    for c in new_t['cases']:
        if not c['ok'] and c['directive'] != 'TODO':
            issues.append(f"tap_failed_case: case {c['number']} ({c['description']}) failed")

    if len(new_t['cases']) < len(old_t['cases']):
        issues.append(
            f"tap_missing_cases: old ran {len(old_t['cases'])} cases, new ran only {len(new_t['cases'])}"
        )

    old_by_desc = {c['description'] or f"#{c['number']}": c for c in old_t['cases']}
    new_by_desc = {c['description'] or f"#{c['number']}": c for c in new_t['cases']}
    for key, oc in old_by_desc.items():
        nc = new_by_desc.get(key)
        if nc is None:
            issues.append(f"tap_dropped_case: old case '{key}' (#{oc['number']}) missing in new run")
            continue
        if oc['directive'] is None and nc['directive'] in ('SKIP', 'TODO'):
            issues.append(
                f"tap_newly_skipped: case '{key}' (#{nc['number']}) became #{nc['directive']} "
                f"(reason: {nc['reason'] or 'none'})"
            )
        elif oc['directive'] != nc['directive'] or oc['reason'] != nc['reason']:
            issues.append(
                f"tap_directive_changed: case '{key}' changed from "
                f"{oc['directive']}:{oc['reason']} to {nc['directive']}:{nc['reason']}"
            )

    return {
        'ok': not issues,
        'old_count': len(old_t['cases']),
        'new_count': len(new_t['cases']),
        'issues': issues,
    }


def _normalize_src_path(raw: str) -> Optional[str]:
    norm = raw.replace('\\', '/')
    if norm.startswith('./'):
        norm = norm[2:]
    if norm.startswith('src/'):
        return norm
    idx = norm.find('/src/')
    if idx != -1:
        return norm[idx + 1:]
    return None


def parse_gcov_jsonl(lines: Iterable[str]) -> Dict[str, Set[Tuple[Any, ...]]]:
    """Parse gcov JSON v2 JSONL stream into positive functions, lines, and taken edges.

    Retains all positive hits under src/ (including headers, load and hot paths).
    Does NOT strip compiler clone suffixes.
    """
    functions: Set[Tuple[str, str]] = set()
    hit_lines: Set[Tuple[str, int]] = set()
    taken_edges: Set[Tuple[str, str, str, int, int, int, int]] = set()
    obj_count = 0

    for lineno, raw in enumerate(lines, 1):
        s = raw.strip()
        if not s:
            continue
        try:
            rec = json.loads(s)
        except json.JSONDecodeError as exc:
            raise ValueError(f'corrupt gcov JSON at line {lineno}: {exc}') from exc
        if not isinstance(rec, dict):
            raise ValueError(f'gcov JSON record at line {lineno} is not an object')
        obj_count += 1
        data_file = str(rec.get('data_file') or rec.get('current_working_directory') or f'tu#{obj_count}')
        # Normalize object identity to src-relative path when present
        obj_rel = _normalize_src_path(data_file) or os.path.basename(data_file)

        for fobj in rec.get('files', []):
            src = _normalize_src_path(str(fobj.get('file', '')))
            if src is None:
                continue
            for fn in fobj.get('functions', []):
                if int(fn.get('execution_count', 0)) > 0:
                    functions.add((src, str(fn.get('name', ABSENT_FUNC))))
            for ln in fobj.get('lines', []):
                lnum = int(ln.get('line_number', 0))
                if int(ln.get('count', 0)) > 0:
                    hit_lines.add((src, lnum))
                fn_name = ln.get('function_name')
                fn_key = str(fn_name) if fn_name else ABSENT_FUNC
                for bidx, br in enumerate(ln.get('branches', [])):
                    if int(br.get('count', 0)) > 0:
                        src_blk = int(br.get('source_block_id', -1))
                        dst_blk = int(br.get('destination_block_id', -1))
                        taken_edges.add((obj_rel, src, fn_key, lnum, src_blk, dst_blk, bidx))

    if obj_count == 0:
        raise ValueError('empty gcov JSONL profile (zero translation units)')
    return {
        'functions': functions,
        'lines': hit_lines,
        'edges': taken_edges,
    }


def load_profile_file(path: str) -> Dict[str, Set[Tuple[Any, ...]]]:
    opener = gzip.open if path.endswith('.gz') else open
    with opener(path, 'rt', encoding='utf-8') as fh:
        return parse_gcov_jsonl(fh)


def union_coverage_sets(sets_list: Iterable[Dict[str, Set[Tuple[Any, ...]]]]) -> Dict[str, Set[Tuple[Any, ...]]]:
    out: Dict[str, Set[Tuple[Any, ...]]] = {'functions': set(), 'lines': set(), 'edges': set()}
    for item in sets_list:
        out['functions'].update(item['functions'])
        out['lines'].update(item['lines'])
        out['edges'].update(item['edges'])
    return out


def compute_repeat_delta(
    run_a: Dict[str, Set[Tuple[Any, ...]]],
    run_b: Dict[str, Set[Tuple[Any, ...]]],
) -> Dict[str, Set[Tuple[Any, ...]]]:
    """Symmetric difference between two unchanged-input runs (repeat baseline)."""
    return {
        'functions': run_a['functions'] ^ run_b['functions'],
        'lines': run_a['lines'] ^ run_b['lines'],
        'edges': run_a['edges'] ^ run_b['edges'],
    }


def check_profile_comparability(old_meta: Dict[str, Any], new_meta: Dict[str, Any]) -> List[str]:
    """Require identical PG version, compiler/gcov version, profile inventory, and build fingerprint."""
    errs: List[str] = []
    for key in ('pg_version', 'gcov_version', 'gcno_count'):
        if old_meta.get(key) != new_meta.get(key):
            errs.append(f'incomparable_{key}: old={old_meta.get(key)!r} vs new={new_meta.get(key)!r}')
    if int(old_meta.get('gcno_count', 0)) <= 0 or int(new_meta.get('gcno_count', 0)) <= 0:
        errs.append('incomplete_profile_inventory: gcno_count must be positive on both sides')
    if 'production_objects_sha256' in old_meta or 'production_objects_sha256' in new_meta:
        if old_meta.get('production_objects_sha256') != new_meta.get('production_objects_sha256'):
            errs.append('incomparable_production_objects: production object digests differ')
    return errs


def compare_coverage_sets(
    old_cov: Dict[str, Set[Tuple[Any, ...]]],
    new_cov: Dict[str, Set[Tuple[Any, ...]]],
    repeat_delta: Optional[Dict[str, Set[Tuple[Any, ...]]]] = None,
    protected_pairs: Optional[List[Tuple[str, Dict[str, Set[Tuple[Any, ...]]], Dict[str, Set[Tuple[Any, ...]]]]]] = None,
    max_witness_items: int = 25,
) -> Dict[str, Any]:
    """Compute old minus new for functions, lines, and taken edges.

    Verdict:
      - FAIL: any repeatable missing function/line/edge (or protected per-case loss).
      - PASS: zero repeatable losses; any unstable-only differences are still
        reported in unstable_missing_sample and counts.
    """
    rdelta = repeat_delta or {'functions': set(), 'lines': set(), 'edges': set()}
    repeatable_missing: Dict[str, List[Any]] = {}
    unstable_missing: Dict[str, List[Any]] = {}
    counts: Dict[str, Dict[str, int]] = {}

    for kind in ('functions', 'lines', 'edges'):
        missing = old_cov[kind] - new_cov[kind]
        rep = sorted(missing - rdelta.get(kind, set()))
        unst = sorted(missing & rdelta.get(kind, set()))
        repeatable_missing[kind] = [list(x) for x in rep[:max_witness_items]]
        unstable_missing[kind] = [list(x) for x in unst[:max_witness_items]]
        counts[kind] = {
            'old': len(old_cov[kind]),
            'new': len(new_cov[kind]),
            'missing_total': len(missing),
            'missing_repeatable': len(rep),
            'missing_unstable': len(unst),
        }

    protected_failures: List[Dict[str, Any]] = []
    for case_name, p_old, p_new in (protected_pairs or []):
        sub = compare_coverage_sets(p_old, p_new, repeat_delta=repeat_delta, max_witness_items=10)
        if sub['verdict'] != 'PASS':
            protected_failures.append({'case': case_name, 'verdict': sub['verdict'], 'counts': sub['counts']})

    has_repeatable = any(counts[k]['missing_repeatable'] > 0 for k in ('functions', 'lines', 'edges')) or any(
        pf['verdict'] == 'FAIL' for pf in protected_failures
    )
    has_unstable = any(counts[k]['missing_unstable'] > 0 for k in ('functions', 'lines', 'edges')) or any(
        pf['verdict'] == 'INCONCLUSIVE' for pf in protected_failures
    )

    if has_repeatable:
        verdict = 'FAIL'
    else:
        verdict = 'PASS'

    return {
        'verdict': verdict,
        'counts': counts,
        'repeatable_missing_sample': repeatable_missing,
        'unstable_missing_sample': unstable_missing,
        'protected_failures': protected_failures,
    }


def can_reuse_exact_move(
    old_case: Dict[str, Any],
    new_case: Dict[str, Any],
    oracle_ok: bool,
    meta_errors: List[str],
) -> bool:
    """Exact byte-move fast path: reuse profiles only with full verified identity."""
    return (
        oracle_ok
        and not meta_errors
        and old_case.get('expanded_sha256') == new_case.get('expanded_sha256')
        and old_case.get('ambient_formats') == new_case.get('ambient_formats')
        and old_case.get('expected_variants') == new_case.get('expected_variants')
        and old_case.get('expected_blobs') == new_case.get('expected_blobs')
    )


def write_witness(witness_dir: str, name: str, payload: Dict[str, Any]) -> str:
    os.makedirs(witness_dir, exist_ok=True)
    safe = re.sub(r'[^A-Za-z0-9._-]+', '_', name)
    if len(safe) > 180:
        safe = f'{safe[:160]}_{_sha256_str(name)[:16]}'
    path = os.path.join(witness_dir, f'{safe}.json.gz')
    with gzip.open(path, 'wt', encoding='utf-8') as fh:
        json.dump(payload, fh, indent=2, sort_keys=True)
        fh.write('\n')
    return path


def measure_raw_profiles(
    repo: str,
    tests: List[str],
    out_dir: str,
    cache_dir: str,
    tmp_dir: str,
    fmt: str = 'f2',
    allow_regress_diff: bool = False,
    jobs: int = 1,
) -> str:
    """Invoke scripts/ci/focus-gen.sh --raw-profile in a private environment."""
    os.makedirs(out_dir, exist_ok=True)
    os.makedirs(cache_dir, exist_ok=True)
    os.makedirs(os.path.join(tmp_dir, 'tmp'), exist_ok=True)
    env = os.environ.copy()
    env['SIFT_FOCUS_CACHE'] = cache_dir
    env['SIFT_TMP'] = tmp_dir
    env['TMPDIR'] = os.path.join(tmp_dir, 'tmp')
    env['LC_ALL'] = 'C'
    env['TZ'] = 'UTC'
    env['SIFT_FORMAT'] = '1' if fmt == 'f1' else '2'
    cmd = ['nice', os.path.join(repo, 'scripts/ci/focus-gen.sh'), '--raw-profile', out_dir]
    if jobs > 1:
        cmd.extend(['--jobs', str(jobs)])
    if allow_regress_diff:
        cmd.append('--allow-regress-diff')
    cmd.extend(tests)
    res = subprocess.run(cmd, cwd=repo, env=env, capture_output=True, text=True, check=False)
    if res.returncode != 0:
        raise RuntimeError(
            f'focus-gen --raw-profile failed (exit {res.returncode}):\n'
            f'stdout: {res.stdout[-1000:]}\nstderr: {res.stderr[-1000:]}'
        )
    return out_dir


def _load_baseline(
    path: str,
    tests: List[str],
    cache: Optional[Dict[str, Dict[str, Set[Tuple[Any, ...]]]]] = None,
) -> Dict[str, Set[Tuple[Any, ...]]]:
    def _load(p: str) -> Dict[str, Set[Tuple[Any, ...]]]:
        rp = os.path.realpath(p)
        if cache is not None and rp in cache:
            return cache[rp]
        cov = load_profile_file(p)
        if cache is not None:
            cache[rp] = cov
        return cov

    if os.path.isdir(path):
        return union_coverage_sets(
            _load(os.path.join(path, 'profiles', f'{t}.jsonl')) for t in tests
        )
    return _load(path)


def _format_unstable_warning(variant: str, result: Dict[str, Any]) -> str:
    counts = result['counts']
    sample = result['unstable_missing_sample']
    parts = [
        f'{e[1]}:{e[3]}({e[2]} {e[4]}->{e[5]}#{e[6]})'
        for e in sample.get('edges', [])
    ]
    if not parts:
        for kind in ('lines', 'functions'):
            for item in sample.get(kind, []):
                parts.append(':'.join(str(x) for x in item))
    total_edges = counts['edges']['missing_unstable']
    total_lines = counts['lines']['missing_unstable']
    total_funcs = counts['functions']['missing_unstable']
    shown = ', '.join(parts)
    if total_edges > len(sample.get('edges', [])):
        shown += f', ... (+{total_edges - len(sample.get("edges", []))} more)'
    return (
        f'::warning::coverage-equivalence ({variant}): PASS with unstable gaps only '
        f'(edges={total_edges}, lines={total_lines}, functions={total_funcs}): {shown}'
    )


def _load_baseline_pair(
    path_a: str,
    path_b: str,
    tests: List[str],
    cache: Optional[Dict[str, Dict[str, Set[Tuple[Any, ...]]]]] = None,
) -> Dict[str, Set[Tuple[Any, ...]]]:
    if os.path.isdir(path_a) and os.path.isdir(path_b):
        common = [
            t for t in dict.fromkeys(tests)
            if os.path.isfile(os.path.join(path_a, 'profiles', f'{t}.jsonl'))
            and os.path.isfile(os.path.join(path_b, 'profiles', f'{t}.jsonl'))
        ]
        if not common:
            return {'functions': set(), 'lines': set(), 'edges': set()}
        return compute_repeat_delta(
            _load_baseline(path_a, common, cache),
            _load_baseline(path_b, common, cache),
        )
    return compute_repeat_delta(
        _load_baseline(path_a, tests, cache),
        _load_baseline(path_b, tests, cache),
    )


def _load_accepted_ledger(path: str) -> List[Dict[str, str]]:
    """Load tab-separated accepted-drops ledger (format, old_test, item, commit, reason)."""
    rows: List[Dict[str, str]] = []
    with open(path, 'r', encoding='utf-8') as fh:
        for lineno, raw in enumerate(fh, 1):
            line = raw.rstrip('\n')
            if not line.strip() or line.lstrip().startswith('#'):
                continue
            parts = line.split('\t')
            if len(parts) != 5:
                raise ValueError(f'{path}:{lineno}: expected 5 tab-separated columns, got {len(parts)}')
            fmt, old_test, item, commit, reason = (p.strip() for p in parts)
            if fmt not in ('f1', 'f2'):
                raise ValueError(f'{path}:{lineno}: invalid format {fmt!r} (expected f1 or f2)')
            if not old_test or not item or not commit or not reason:
                raise ValueError(f'{path}:{lineno}: empty required column')
            rows.append({
                'line': lineno,
                'format': fmt,
                'old_test': old_test,
                'item': item,
                'commit': commit,
                'reason': reason,
            })
    return rows


def _parse_ledger_item(item: str) -> Tuple[str, Optional[Tuple[int, int]], Optional[str]]:
    """Parse 'file:line', 'file:start-end', or 'file:func'."""
    if ':' not in item:
        raise ValueError(f'invalid ledger item {item!r}: expected file:line[-end] or file:func')
    src, spec = item.rsplit(':', 1)
    m_range = re.match(r'^(\d+)-(\d+)$', spec)
    if m_range:
        lo, hi = int(m_range.group(1)), int(m_range.group(2))
        if lo > hi:
            raise ValueError(f'invalid ledger line range {item!r}: {lo} > {hi}')
        return src, (lo, hi), None
    m_line = re.match(r'^(\d+)$', spec)
    if m_line:
        ln = int(m_line.group(1))
        return src, (ln, ln), None
    return src, None, spec


def _match_ledger_item(
    item: str,
    rep_funcs: Set[Tuple[Any, ...]],
    rep_lines: Set[Tuple[Any, ...]],
    rep_edges: Set[Tuple[Any, ...]],
) -> Tuple[Set[Tuple[Any, ...]], Set[Tuple[Any, ...]], Set[Tuple[Any, ...]]]:
    """Return subsets of repeatable missing (funcs, lines, edges) matched by item."""
    src, line_range, func_name = _parse_ledger_item(item)
    if line_range is not None:
        lo, hi = line_range
        mf: Set[Tuple[Any, ...]] = set()
        ml = {x for x in rep_lines if x[0] == src and lo <= int(x[1]) <= hi}
        me = {x for x in rep_edges if x[1] == src and lo <= int(x[3]) <= hi}
        return mf, ml, me
    mf = {x for x in rep_funcs if x[0] == src and x[1] == func_name}
    ml = set()
    me = {x for x in rep_edges if x[1] == src and x[2] == func_name}
    return mf, ml, me


def _commit_status(repo: str, base: str, commit: str) -> Tuple[str, str]:
    """Return (status, reason): 'in_range', 'pre_base', or 'out_of_range'."""
    def _is_ancestor(anc: str, desc: str) -> bool:
        return subprocess.run(
            ['git', '-C', repo, 'merge-base', '--is-ancestor', anc, desc],
            capture_output=True,
            text=True,
            check=False,
        ).returncode == 0

    if not _is_ancestor(commit, 'HEAD'):
        return 'out_of_range', f'commit {commit} is not an ancestor of HEAD'
    if _is_ancestor(commit, base):
        return 'pre_base', ''
    if not _is_ancestor(base, commit):
        return 'out_of_range', f'commit {commit} is not a descendant of base {base}'
    return 'in_range', ''


def _cmd_compare_profiles(args: argparse.Namespace) -> int:
    old_meta = json.load(open(os.path.join(args.old_dir, 'meta.json'), encoding='utf-8'))
    new_meta = json.load(open(os.path.join(args.new_dir, 'meta.json'), encoding='utf-8'))
    meta_errs = check_profile_comparability(old_meta, new_meta)

    file_cache: Dict[str, Dict[str, Set[Tuple[Any, ...]]]] = {}

    def _load_cached(path: str) -> Dict[str, Set[Tuple[Any, ...]]]:
        rp = os.path.realpath(path)
        if rp not in file_cache:
            file_cache[rp] = load_profile_file(path)
        return file_cache[rp]

    old_covs = [_load_cached(os.path.join(args.old_dir, 'profiles', f'{t}.jsonl')) for t in args.old_tests]
    new_covs = [_load_cached(os.path.join(args.new_dir, 'profiles', f'{t}.jsonl')) for t in args.new_tests]
    old_union = union_coverage_sets(old_covs)
    new_union = union_coverage_sets(new_covs)

    repeat_delta: Optional[Dict[str, Set[Tuple[Any, ...]]]] = None
    pairs: List[Tuple[str, str]] = []
    if args.baseline_a and args.baseline_b:
        pairs.append((args.baseline_a, args.baseline_b))
    for pair in (args.baseline_pair or []):
        pairs.append((pair[0], pair[1]))
    if pairs:
        repeat_delta = {'functions': set(), 'lines': set(), 'edges': set()}
        all_tests = list(args.old_tests) + list(args.new_tests)
        for pa, pb in pairs:
            delta = _load_baseline_pair(pa, pb, all_tests, file_cache)
            for kind in ('functions', 'lines', 'edges'):
                repeat_delta[kind].update(delta[kind])

    result = compare_coverage_sets(old_union, new_union, repeat_delta=repeat_delta)
    rdelta = repeat_delta or {'functions': set(), 'lines': set(), 'edges': set()}
    rep_sets = {
        kind: set((old_union[kind] - new_union[kind]) - rdelta.get(kind, set()))
        for kind in ('functions', 'lines', 'edges')
    }
    if args.accepted_ledger:
        fmt = args.variant.split(':', 1)[0]
        old_test_set = set(args.old_tests)
        ledger_rows = _load_accepted_ledger(args.accepted_ledger)
        accepted_rows: List[Dict[str, Any]] = []
        stale_rows: List[Dict[str, Any]] = []
        pre_base_rows: List[Dict[str, Any]] = []
        out_of_range_rows: List[Dict[str, Any]] = []
        matched_sets: Dict[str, Set[Tuple[Any, ...]]] = {
            'functions': set(),
            'lines': set(),
            'edges': set(),
        }
        for row in ledger_rows:
            if row['format'] != fmt:
                continue
            if args.base:
                status, why = _commit_status(args.repo, args.base, row['commit'])
                if status == 'pre_base':
                    pre_base_rows.append(row)
                    continue
                if status != 'in_range':
                    out_of_range_rows.append({**row, 'error': why})
            if row['old_test'] not in old_test_set:
                continue
            mf, ml, me = _match_ledger_item(
                row['item'],
                rep_sets['functions'],
                rep_sets['lines'],
                rep_sets['edges'],
            )
            if mf or ml or me:
                matched_sets['functions'].update(mf)
                matched_sets['lines'].update(ml)
                matched_sets['edges'].update(me)
                accepted_rows.append({
                    **row,
                    'matched': {
                        'functions': len(mf),
                        'lines': len(ml),
                        'edges': len(me),
                    },
                })
            else:
                stale_rows.append(row)
        for kind in ('functions', 'lines', 'edges'):
            rep_sets[kind] -= matched_sets[kind]
            rep_sorted = sorted(rep_sets[kind])
            result['repeatable_missing_sample'][kind] = [list(x) for x in rep_sorted[:25]]
            result['counts'][kind]['missing_repeatable'] = len(rep_sorted)
            result['counts'][kind]['missing_accepted'] = len(matched_sets[kind])
        result['accepted_ledger_rows'] = accepted_rows
        result['stale_ledger_rows'] = stale_rows
        result['pre_base_ledger_rows'] = pre_base_rows
        result['out_of_range_ledger_rows'] = out_of_range_rows
        has_repeatable = (
            any(result['counts'][k]['missing_repeatable'] > 0 for k in ('functions', 'lines', 'edges'))
            or any(pf['verdict'] == 'FAIL' for pf in result['protected_failures'])
        )
        if has_repeatable or stale_rows or out_of_range_rows:
            result['verdict'] = 'FAIL'
        else:
            result['verdict'] = 'PASS'

    if result['verdict'] == 'FAIL' and not meta_errs:
        result['repeatable_missing_old_tests'] = sorted({
            t for t, cov in zip(args.old_tests, old_covs)
            if any(cov[kind] & rep_sets[kind] for kind in ('functions', 'lines', 'edges'))
        })
    if meta_errs:
        result['verdict'] = 'FAIL'
        result['comparability_errors'] = meta_errs

    report = {
        'mode': 'enforce' if args.enforce else 'report-only',
        'variant': args.variant,
        'old_tests': args.old_tests,
        'new_tests': args.new_tests,
        'old_meta': old_meta,
        'new_meta': new_meta,
        'result': result,
    }
    witness_path = None
    if args.witness_dir:
        wname = args.witness_name or f"{args.variant}_{'_'.join(args.old_tests)}"
        witness_path = write_witness(args.witness_dir, wname, report)
        report['witness_path'] = witness_path

    print(json.dumps(report, indent=2, sort_keys=True))
    if args.enforce:
        if result['verdict'] == 'FAIL':
            return 1
        if any(result['counts'][k]['missing_unstable'] > 0 for k in ('functions', 'lines', 'edges')):
            print(_format_unstable_warning(args.variant, result), file=sys.stderr)
            return 0
    return 0


def main(argv: List[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest='cmd')

    p_cmp = sub.add_parser('compare-profiles', help='compare raw gcov JSONL profile unions')
    p_cmp.add_argument('--old-dir', required=True)
    p_cmp.add_argument('--new-dir', required=True)
    p_cmp.add_argument('--old-tests', nargs='+', required=True)
    p_cmp.add_argument('--new-tests', nargs='+', required=True)
    p_cmp.add_argument('--variant', default='f2:default')
    p_cmp.add_argument('--baseline-a', default=None, help='repeat baseline run 1 .jsonl or profile dir')
    p_cmp.add_argument('--baseline-b', default=None, help='repeat baseline run 2 .jsonl or profile dir')
    p_cmp.add_argument(
        '--baseline-pair',
        action='append',
        nargs=2,
        metavar=('A', 'B'),
        default=None,
        help='additional repeat baseline pair (files or profile dirs) to union into repeat_delta',
    )
    p_cmp.add_argument('--witness-dir', default=None, help='directory for compressed .json.gz witness')
    p_cmp.add_argument('--witness-name', default=None)
    p_cmp.add_argument('--accepted-ledger', default=None, help='TSV ledger of accepted coverage drops')
    p_cmp.add_argument('--base', default=None, help='base ref for checking ledger commit is in base..HEAD')
    p_cmp.add_argument('--repo', default='.', help='git repo root for ledger commit ancestry checks')
    p_cmp.add_argument('--report-only', action='store_true', default=True)
    p_cmp.add_argument('--enforce', action='store_true', default=False)

    p_meas = sub.add_parser('measure', help='export raw gcov JSON v2 profiles via focus-gen.sh')
    p_meas.add_argument('--repo', default='.')
    p_meas.add_argument('--out-dir', required=True)
    p_meas.add_argument('--cache-dir', required=True)
    p_meas.add_argument('--tmp-dir', required=True)
    p_meas.add_argument('--format', choices=('f1', 'f2'), default='f2')
    p_meas.add_argument('--jobs', type=int, default=1)
    p_meas.add_argument('--allow-regress-diff', action='store_true', default=False)
    p_meas.add_argument('tests', nargs='+')

    p_sql = sub.add_parser('compare-sql-outputs', help='compare two psql output files')
    p_sql.add_argument('--old', required=True)
    p_sql.add_argument('--new', required=True)
    p_sql.add_argument('--unordered', action='store_true')
    p_sql.add_argument('--strict-echo', action='store_true')
    p_sql.add_argument('--null-marker', default='<NULL>')

    p_tap = sub.add_parser('compare-tap-outputs', help='compare two TAP output files')
    p_tap.add_argument('--old', required=True)
    p_tap.add_argument('--new', required=True)

    args = ap.parse_args(argv)
    if args.cmd == 'compare-profiles':
        return _cmd_compare_profiles(args)
    if args.cmd == 'measure':
        out = measure_raw_profiles(
            args.repo,
            args.tests,
            args.out_dir,
            args.cache_dir,
            args.tmp_dir,
            fmt=args.format,
            allow_regress_diff=args.allow_regress_diff,
            jobs=args.jobs,
        )
        print(f'coverage-equivalence: raw profiles exported to {out}')
        return 0
    if args.cmd == 'compare-sql-outputs':
        res = compare_psql_outputs(
            open(args.old, encoding='utf-8').read(),
            open(args.new, encoding='utf-8').read(),
            ordered=not args.unordered,
            ignore_echo=not args.strict_echo,
            null_marker=args.null_marker,
        )
        print(json.dumps(res, indent=2, sort_keys=True))
        return 0 if res['ok'] else 1
    if args.cmd == 'compare-tap-outputs':
        res = compare_tap_outputs(
            open(args.old, encoding='utf-8').read(),
            open(args.new, encoding='utf-8').read(),
        )
        print(json.dumps(res, indent=2, sort_keys=True))
        return 0 if res['ok'] else 1
    ap.print_help()
    return 2


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
