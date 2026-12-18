#!/usr/bin/env python3
"""Short-lived, blob-bound case ledger for test consolidation and proof checks.

Diffs merge-base and head with rename detection disabled, closes over SQL
includes (\\i / \\ir), TAP helper libraries, expected variants, isolation specs,
and test manifests, then builds and validates a per-assertion mapping from every
affected old observation to a running successor.

Usage:
  scripts/ci/case-ledger.py build --base REF --head REF [--repo DIR]
      [--mapping JSON] [--dynamic-callers JSON] [--out FILE]
  scripts/ci/case-ledger.py validate --ledger FILE
  scripts/ci/case-ledger.py --selftest
"""
from __future__ import annotations

import argparse
import collections
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
from typing import Dict, List, Optional, Set, Tuple

SQL_INC_RE = re.compile(r'^\s*\\(i|ir)\s+(\S+)')
TAP_SOURCE_RE = re.compile(r'^\s*(?:source|\.)\s+["\']?([^"\'\s#]+)["\']?')
TAP_ASSERT_RE = re.compile(
    r'^\s*(?:ok|not_ok|is|isnt|like|unlike|cmp_ok|pass|fail|tap_ok|tap_is|check_eq|check_ok)\b'
)
ISO_PERM_RE = re.compile(r'^\s*permutation\b', re.I)

OBLIGATION_FIELDS = (
    'setup',
    'data',
    'repetition',
    'state',
    'session',
    'variant',
    'oracle',
    'trigger',
    'defect_sensitivity',
)


def _git(repo: str, *args: str, check: bool = True) -> subprocess.CompletedProcess:
    return subprocess.run(
        ['git', '-C', repo, *args],
        capture_output=True,
        text=True,
        check=check,
    )


def _sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode('utf-8')).hexdigest()


class TreeSnapshot:
    """Read-only view of a git commit/tree without checking it out."""

    def __init__(self, repo: str, rev: str):
        self.repo = repo
        self.rev = rev
        self.sha = _git(repo, 'rev-parse', '--verify', f'{rev}^{{commit}}').stdout.strip()
        self._blobs: Dict[str, str] = {}
        self._content_cache: Dict[str, str] = {}
        res = _git(repo, 'ls-tree', '-r', '-z', self.sha)
        for entry in res.stdout.split('\0'):
            if not entry:
                continue
            meta, _, path = entry.partition('\t')
            parts = meta.split()
            if len(parts) >= 3 and parts[1] == 'blob':
                self._blobs[path] = parts[2]

    def exists(self, path: str) -> bool:
        return os.path.normpath(path) in self._blobs

    def blob_sha(self, path: str) -> Optional[str]:
        return self._blobs.get(os.path.normpath(path))

    def files_under(self, prefix: str, suffix: str = '') -> List[str]:
        pref = prefix.rstrip('/') + '/'
        return sorted(
            p for p in self._blobs
            if p.startswith(pref) and (not suffix or p.endswith(suffix))
        )

    def read(self, path: str) -> str:
        norm = os.path.normpath(path)
        if norm not in self._content_cache:
            blob = self._blobs.get(norm)
            if blob is None:
                raise FileNotFoundError(f'{norm} not in {self.sha}')
            res = subprocess.run(
                ['git', '-C', self.repo, 'cat-file', 'blob', blob],
                capture_output=True,
                check=True,
            )
            self._content_cache[norm] = res.stdout.decode('utf-8', errors='replace')
        return self._content_cache[norm]


def _resolve_sql_include(rel_file: str, kind: str, target: str, is_top_level: bool) -> str:
    if kind == 'ir' and not is_top_level:
        return os.path.normpath(os.path.join(os.path.dirname(rel_file), target))
    return os.path.normpath(target)


def expand_sql_file(
    tree: TreeSnapshot,
    rel_path: str,
    dynamic_callers: Optional[Dict[str, List[str]]] = None,
) -> Tuple[str, List[str], List[str]]:
    """Expand \\i and \\ir includes recursively.

    Returns (expanded_sql, included_files_sorted, errors).
    """
    included: Set[str] = set()
    errors: List[str] = []
    dyn = dynamic_callers or {}

    def walk(path: str, is_top: bool, stack: List[str]) -> str:
        norm = os.path.normpath(path)
        if norm in stack:
            cyc = ' -> '.join(stack[stack.index(norm):] + [norm])
            errors.append(f'{norm}: SQL include cycle detected ({cyc})')
            return ''
        if not tree.exists(norm):
            errors.append(f'{stack[-1] if stack else norm}: missing SQL include {norm}')
            return ''
        stack.append(norm)
        out_lines: List[str] = []
        text = tree.read(norm)
        for lineno, line in enumerate(text.splitlines(keepends=True), 1):
            m = SQL_INC_RE.match(line)
            if not m:
                out_lines.append(line)
                continue
            kind, raw_target = m.group(1), m.group(2).strip('\'"')
            if raw_target.startswith(':') or '$' in raw_target or '`' in raw_target:
                key = f'{norm}:{lineno}'
                explicit = dyn.get(key) or dyn.get(norm)
                if not explicit:
                    errors.append(
                        f'{norm}:{lineno}: unmapped dynamic \\{kind} {raw_target}: '
                        'declare explicit targets via --dynamic-callers or use a literal path'
                    )
                    continue
                for exp_target in explicit:
                    exp_norm = os.path.normpath(exp_target)
                    included.add(exp_norm)
                    out_lines.append(walk(exp_norm, False, stack))
                continue
            resolved = _resolve_sql_include(norm, kind, raw_target, is_top)
            if not tree.exists(resolved):
                errors.append(
                    f'{norm}:{lineno}: \\{kind} {raw_target} resolves to missing {resolved}'
                )
                continue
            included.add(resolved)
            out_lines.append(walk(resolved, False, stack))
        stack.pop()
        return ''.join(out_lines)

    expanded = walk(rel_path, rel_path.startswith('test/sql/'), [])
    return expanded, sorted(included), errors


def split_sql_statements(sql_text: str) -> List[Dict[str, object]]:
    """Split expanded SQL into ordered executable statement records."""
    stmts: List[Dict[str, object]] = []
    buf: List[str] = []
    in_single = False
    in_double = False
    dollar_tag: Optional[str] = None
    last_comment_label = ''

    for line in sql_text.splitlines():
        stripped = line.strip()
        if not in_single and not in_double and dollar_tag is None:
            if not stripped:
                continue
            if stripped.startswith('--'):
                if not buf:
                    last_comment_label = stripped.lstrip('-').strip()[:80]
                continue
            if stripped.startswith('\\'):
                if stripped.startswith('\\gexec') and buf:
                    raw = '\n'.join(buf).strip()
                    if raw:
                        stmts.append(_make_stmt_record(len(stmts) + 1, raw, last_comment_label))
                    buf = []
                    last_comment_label = ''
                continue

        i = 0
        cur: List[str] = []
        n = len(line)
        while i < n:
            ch = line[i]
            if dollar_tag is not None:
                if line.startswith(dollar_tag, i):
                    cur.append(dollar_tag)
                    i += len(dollar_tag)
                    dollar_tag = None
                    continue
                cur.append(ch)
                i += 1
                continue
            if in_single:
                cur.append(ch)
                if ch == "'" and i + 1 < n and line[i + 1] == "'":
                    cur.append("'")
                    i += 2
                    continue
                if ch == "'":
                    in_single = False
                i += 1
                continue
            if in_double:
                cur.append(ch)
                if ch == '"':
                    in_double = False
                i += 1
                continue
            if ch == '-' and i + 1 < n and line[i + 1] == '-':
                break
            if ch == "'":
                in_single = True
                cur.append(ch)
                i += 1
                continue
            if ch == '"':
                in_double = True
                cur.append(ch)
                i += 1
                continue
            if ch == '$':
                m = re.match(r'\$[A-Za-z_0-9]*\$', line[i:])
                if m:
                    dollar_tag = m.group(0)
                    cur.append(dollar_tag)
                    i += len(dollar_tag)
                    continue
            if ch == ';':
                cur.append(';')
                buf.append(''.join(cur))
                raw = '\n'.join(buf).strip()
                if raw and raw != ';':
                    stmts.append(_make_stmt_record(len(stmts) + 1, raw, last_comment_label))
                buf = []
                cur = []
                last_comment_label = ''
                i += 1
                continue
            cur.append(ch)
            i += 1
        if cur:
            buf.append(''.join(cur))

    tail = '\n'.join(buf).strip()
    if tail and tail != ';':
        stmts.append(_make_stmt_record(len(stmts) + 1, tail, last_comment_label))
    return stmts


def _make_stmt_record(ordinal: int, sql: str, label: str) -> Dict[str, object]:
    norm_ws = ' '.join(sql.split())
    upper = norm_ws.upper()
    if upper.startswith('EXPLAIN'):
        kind = 'explain'
    elif upper.startswith(('SET ', 'RESET ', 'BEGIN', 'COMMIT', 'ROLLBACK', 'SAVEPOINT')):
        kind = 'session'
    elif upper.startswith(('CREATE ', 'ALTER ', 'DROP ', 'VACUUM', 'ANALYZE')):
        kind = 'setup'
    elif upper.startswith(('INSERT ', 'UPDATE ', 'DELETE ', 'COPY ', 'TRUNCATE ')):
        kind = 'dml'
    else:
        kind = 'query'
    return {
        'ordinal': ordinal,
        'kind': kind,
        'label': label,
        'sha256': _sha256_text(norm_ws),
        'preview': norm_ws[:100],
    }


def extract_tap_assertions(text: str) -> List[Dict[str, object]]:
    out: List[Dict[str, object]] = []
    for lineno, line in enumerate(text.splitlines(), 1):
        if TAP_ASSERT_RE.match(line):
            norm = ' '.join(line.strip().split())
            out.append({
                'ordinal': len(out) + 1,
                'kind': 'tap_assert',
                'label': f'line:{lineno}',
                'sha256': _sha256_text(norm),
                'preview': norm[:100],
            })
    if not out:
        out.append({
            'ordinal': 1,
            'kind': 'tap_script',
            'label': 'script',
            'sha256': _sha256_text(text),
            'preview': 'tap script',
        })
    return out


def extract_isolation_assertions(text: str) -> List[Dict[str, object]]:
    out: List[Dict[str, object]] = []
    for lineno, line in enumerate(text.splitlines(), 1):
        if ISO_PERM_RE.match(line):
            norm = ' '.join(line.strip().split())
            out.append({
                'ordinal': len(out) + 1,
                'kind': 'isolation_permutation',
                'label': f'line:{lineno}',
                'sha256': _sha256_text(norm),
                'preview': norm[:100],
            })
    if not out:
        out.append({
            'ordinal': 1,
            'kind': 'isolation_spec',
            'label': 'spec',
            'sha256': _sha256_text(text),
            'preview': 'isolation spec',
        })
    return out


def _read_format1_skips(tree: TreeSnapshot) -> List[str]:
    if not tree.exists('scripts/ci/format1-skip.txt'):
        return []
    pats: List[str] = []
    for line in tree.read('scripts/ci/format1-skip.txt').splitlines():
        s = line.split('#', 1)[0].strip()
        if s:
            pats.extend(s.split())
    return pats


def _is_f1_skipped(stem: str, patterns: List[str]) -> bool:
    job = f'installcheck-{stem}'
    for pat in patterns:
        if pat.endswith('*'):
            if job.startswith(pat[:-1]):
                return True
        elif job == pat:
            return True
    return False


def _read_smoke_set(tree: TreeSnapshot) -> Set[str]:
    if not tree.exists('scripts/ci/smoke.txt'):
        return set()
    return {
        line.strip()
        for line in tree.read('scripts/ci/smoke.txt').splitlines()
        if line.strip() and not line.strip().startswith('#')
    }


def _expected_variants(tree: TreeSnapshot, stem: str, out_prefix: str = 'test/expected') -> List[str]:
    variants: List[str] = []
    base_out = f'{out_prefix}/{stem}.out'
    if tree.exists(base_out):
        variants.append('default')
    for idx in range(1, 20):
        alt = f'{out_prefix}/{stem}_{idx}.out'
        if tree.exists(alt):
            variants.append(f'_{idx}')
    return variants


def collect_tree_cases(
    tree: TreeSnapshot,
    changed_paths: Set[str],
    dynamic_callers: Optional[Dict[str, List[str]]] = None,
) -> Tuple[Dict[str, Dict[str, object]], List[str]]:
    """Close over helpers, expected outputs, and manifests to find all affected cases."""
    errors: List[str] = []
    cases: Dict[str, Dict[str, object]] = {}
    f1_skips = _read_format1_skips(tree)
    smoke_set = _read_smoke_set(tree)

    # 1. SQL tests + reverse closure over \i / \ir includes and expected outputs
    sql_files = tree.files_under('test/sql', '.sql')
    changed_sql_helpers = {p for p in changed_paths if p.startswith('test/common/sql/')}
    changed_expected_stems: Set[str] = set()
    for p in changed_paths:
        if p.startswith('test/expected/') and p.endswith('.out'):
            stem = p[len('test/expected/'):-4]
            changed_expected_stems.add(stem)
            m = re.fullmatch(r'(.*)_\d+', stem)
            if m and tree.exists(f'test/sql/{m.group(1)}.sql'):
                changed_expected_stems.add(m.group(1))

    for rel in sql_files:
        stem = rel[len('test/sql/'):-4]
        direct = (rel in changed_paths) or (stem in changed_expected_stems)
        # Only expand every SQL file if helpers changed or it is directly changed
        if not direct and not changed_sql_helpers:
            continue
        expanded, includes, inc_errs = expand_sql_file(tree, rel, dynamic_callers)
        affected_via_helper = bool(changed_sql_helpers.intersection(includes))
        if not direct and not affected_via_helper:
            continue
        errors.extend(inc_errs)
        case_id = f'sql:{stem}'
        ambient_formats = ['f2'] if _is_f1_skipped(stem, f1_skips) else ['f2', 'f1']
        exp_variants = _expected_variants(tree, stem)
        exp_blobs = {}
        for v in exp_variants:
            ep = f'test/expected/{stem}.out' if v == 'default' else f'test/expected/{stem}{v}.out'
            if tree.exists(ep):
                exp_blobs[v] = tree.blob_sha(ep)
        stmts = split_sql_statements(expanded)
        cases[case_id] = {
            'case_id': case_id,
            'driver': 'sql',
            'stem': stem,
            'feature_id': stem.rsplit('/', 1)[0] if '/' in stem else stem,
            'path': rel,
            'blob_sha': tree.blob_sha(rel),
            'includes': {inc: tree.blob_sha(inc) for inc in includes},
            'expanded_sha256': _sha256_text(expanded),
            'ambient_formats': ambient_formats,
            'expected_variants': exp_variants,
            'expected_blobs': exp_blobs,
            'in_smoke': stem in smoke_set,
            'assertions': stmts,
        }

    # 2. TAP scripts + reverse closure over test/t/lib/
    changed_tap_libs = {p for p in changed_paths if p.startswith('test/t/lib/')}
    for ext in ('.sh', '.pl'):
        for rel in tree.files_under('test/t', ext):
            if rel.startswith('test/t/lib/'):
                continue
            text = tree.read(rel)
            direct = rel in changed_paths
            via_lib = any(os.path.basename(lib) in text for lib in changed_tap_libs)
            if not direct and not via_lib:
                continue
            stem = rel[len('test/t/'):-len(ext)]
            case_id = f'tap:{stem}'
            cases[case_id] = {
                'case_id': case_id,
                'driver': 'tap',
                'stem': stem,
                'feature_id': stem.rsplit('/', 1)[0] if '/' in stem else stem,
                'path': rel,
                'blob_sha': tree.blob_sha(rel),
                'includes': {},
                'expanded_sha256': _sha256_text(text),
                'ambient_formats': ['f2'],
                'expected_variants': ['tap'],
                'expected_blobs': {},
                'in_smoke': False,
                'assertions': extract_tap_assertions(text),
            }

    # 3. Isolation specs
    changed_iso_stems: Set[str] = set()
    for p in changed_paths:
        if p.startswith('test/isolation/expected/') and p.endswith('.out'):
            stem = p[len('test/isolation/expected/'):-4]
            changed_iso_stems.add(stem)
            m = re.fullmatch(r'(.*)_\d+', stem)
            if m and tree.exists(f'test/isolation/specs/{m.group(1)}.spec'):
                changed_iso_stems.add(m.group(1))
    for rel in tree.files_under('test/isolation/specs', '.spec'):
        stem = rel[len('test/isolation/specs/'):-5]
        if rel not in changed_paths and stem not in changed_iso_stems:
            continue
        text = tree.read(rel)
        case_id = f'isolation:{stem}'
        cases[case_id] = {
            'case_id': case_id,
            'driver': 'isolation',
            'stem': stem,
            'feature_id': stem.rsplit('/', 1)[0] if '/' in stem else stem,
            'path': rel,
            'blob_sha': tree.blob_sha(rel),
            'includes': {},
            'expanded_sha256': _sha256_text(text),
            'ambient_formats': ['f2'],
            'expected_variants': _expected_variants(tree, stem, 'test/isolation/expected'),
            'expected_blobs': {},
            'in_smoke': False,
            'assertions': extract_isolation_assertions(text),
        }

    return cases, errors


def _default_obligations(case_obj: Dict[str, object], stmt: Dict[str, object], variant: str) -> Dict[str, str]:
    return {
        'setup': str(case_obj.get('driver', 'sql')),
        'data': str(stmt.get('sha256', ''))[:16],
        'repetition': '1',
        'state': 'clean_db',
        'session': 'single',
        'variant': variant,
        'oracle': str(stmt.get('kind', 'query')),
        'trigger': 'smoke' if case_obj.get('in_smoke') else 'standard',
        'defect_sensitivity': str(stmt.get('kind', 'query')),
    }


def build_ledger(
    repo: str,
    base_ref: str,
    head_ref: str,
    explicit_mappings: Optional[List[Dict[str, object]]] = None,
    dynamic_callers: Optional[Dict[str, List[str]]] = None,
) -> Dict[str, object]:
    """Build a blob-bound ledger between base_ref and head_ref with rename detection off."""
    base_tree = TreeSnapshot(repo, base_ref)
    head_tree = TreeSnapshot(repo, head_ref)

    diff_res = _git(repo, 'diff', '--no-renames', '--name-status', base_tree.sha, head_tree.sha)
    changed_paths: Set[str] = set()
    diff_entries: List[Dict[str, str]] = []
    for line in diff_res.stdout.splitlines():
        if not line.strip():
            continue
        parts = line.split('\t')
        status, path = parts[0], parts[1]
        changed_paths.add(path)
        diff_entries.append({'status': status, 'path': path})

    # Manifest changes (format1-skip.txt, smoke.txt) affect every test whose status flipped.
    if 'scripts/ci/format1-skip.txt' in changed_paths:
        old_skips = _read_format1_skips(base_tree)
        new_skips = _read_format1_skips(head_tree)
        all_sql = set(base_tree.files_under('test/sql', '.sql')) | set(head_tree.files_under('test/sql', '.sql'))
        for rel in all_sql:
            stem = rel[len('test/sql/'):-4]
            if _is_f1_skipped(stem, old_skips) != _is_f1_skipped(stem, new_skips):
                changed_paths.add(rel)
    if 'scripts/ci/smoke.txt' in changed_paths:
        flipped = _read_smoke_set(base_tree) ^ _read_smoke_set(head_tree)
        for stem in flipped:
            changed_paths.add(f'test/sql/{stem}.sql')

    old_cases, old_errs = collect_tree_cases(base_tree, changed_paths, dynamic_callers)
    new_cases, new_errs = collect_tree_cases(head_tree, changed_paths, dynamic_callers)

    errors: List[str] = []
    errors.extend(f'base: {e}' for e in old_errs)
    errors.extend(f'head: {e}' for e in new_errs)

    rows: List[Dict[str, object]] = []
    exact_moves: List[Dict[str, str]] = []
    explicit_by_old: Dict[Tuple[str, int, str], List[Dict[str, object]]] = collections.defaultdict(list)
    explicit_case_map: Dict[str, str] = {}

    if explicit_mappings:
        for idx, item in enumerate(explicit_mappings, 1):
            oc = str(item.get('old_case', '')).strip()
            nc = str(item.get('new_case', '')).strip()
            if not oc or not nc:
                errors.append(f'mapping[{idx}]: missing old_case or new_case')
                continue
            if 'old_ordinal' in item:
                ov = str(item.get('variant', 'f2:default'))
                explicit_by_old[(oc, int(item['old_ordinal']), ov)].append(item)
            else:
                if oc in explicit_case_map and explicit_case_map[oc] != nc:
                    errors.append(f'mapping[{idx}]: ambiguous case mapping for {oc}: {explicit_case_map[oc]} vs {nc}')
                explicit_case_map[oc] = nc

    # Index head cases by expanded_sha256 for exact byte-move detection
    head_by_expanded: Dict[str, List[str]] = collections.defaultdict(list)
    for cid, cobj in new_cases.items():
        head_by_expanded[str(cobj['expanded_sha256'])].append(cid)

    # Check for typos in explicit_mappings (old_case / new_case not found)
    if explicit_mappings:
        for idx, item in enumerate(explicit_mappings, 1):
            oc = str(item.get('old_case', '')).strip()
            nc = str(item.get('new_case', '')).strip()
            if oc and oc not in old_cases:
                errors.append(f'mapping[{idx}]: old_case "{oc}" does not exist in base affected cases (typo or stale)')
            if nc and nc not in new_cases:
                errors.append(f'mapping[{idx}]: new_case "{nc}" does not exist in head affected cases (typo or missing)')

    for old_cid in sorted(old_cases):
        oc = old_cases[old_cid]
        old_variants = [
            f'{fmt}:{ev}'
            for fmt in oc['ambient_formats']
            for ev in (oc['expected_variants'] or ['default'])
        ]
        # Determine default target case if any
        target_cid: Optional[str] = None
        mapping_kind = 'identity'
        if old_cid in explicit_case_map:
            target_cid = explicit_case_map[old_cid]
            mapping_kind = 'explicit'
        elif old_cid in new_cases:
            target_cid = old_cid
            mapping_kind = 'identity'
        else:
            # Check exact byte move (unique match with identical expanded SQL + variants + expected blobs)
            cands = [
                cid for cid in head_by_expanded.get(str(oc['expanded_sha256']), [])
                if cid not in old_cases
            ]
            if len(cands) == 1:
                cand_obj = new_cases[cands[0]]
                if (
                    cand_obj['ambient_formats'] == oc['ambient_formats']
                    and cand_obj['expected_variants'] == oc['expected_variants']
                    and cand_obj['expected_blobs'] == oc['expected_blobs']
                ):
                    target_cid = cands[0]
                    mapping_kind = 'exact_move'
                    exact_moves.append({'old_case': old_cid, 'new_case': target_cid})

        for variant in old_variants:
            for stmt in oc['assertions']:
                ord_num = int(stmt['ordinal'])
                key = (old_cid, ord_num, variant)
                if key in explicit_by_old:
                    matches = explicit_by_old[key]
                    if len(matches) > 1:
                        errors.append(
                            f'duplicate mapping for {old_cid}#{ord_num} ({variant}): {len(matches)} entries'
                        )
                        continue
                    m = matches[0]
                    nc = str(m['new_case'])
                    nord = int(m.get('new_ordinal', ord_num))
                    oblig = _default_obligations(oc, stmt, variant)
                    for field in OBLIGATION_FIELDS:
                        if field in m:
                            oblig[field] = str(m[field])
                    rows.append({
                        'ledger_id': f'{old_cid}#{ord_num}@{variant}',
                        'feature_id': oc['feature_id'],
                        'old_case': old_cid,
                        'old_ordinal': ord_num,
                        'new_case': nc,
                        'new_ordinal': nord,
                        'mapping_kind': 'explicit',
                        **oblig,
                    })
                elif target_cid is not None and target_cid in new_cases:
                    nc_obj = new_cases[target_cid]
                    new_variants = [
                        f'{fmt}:{ev}'
                        for fmt in nc_obj['ambient_formats']
                        for ev in (nc_obj['expected_variants'] or ['default'])
                    ]
                    if variant not in new_variants:
                        errors.append(
                            f'lost_variant_tuple: {old_cid}#{ord_num} requires variant {variant}, '
                            f'but successor {target_cid} only runs {new_variants}'
                        )
                        continue
                    new_ords = {int(s['ordinal']) for s in nc_obj['assertions']}
                    if ord_num not in new_ords:
                        errors.append(
                            f'unmapped_ordinal: {old_cid}#{ord_num} ({variant}) has no ordinal {ord_num} '
                            f'in successor {target_cid} (max {max(new_ords) if new_ords else 0})'
                        )
                        continue
                    oblig = _default_obligations(oc, stmt, variant)
                    rows.append({
                        'ledger_id': f'{old_cid}#{ord_num}@{variant}',
                        'feature_id': oc['feature_id'],
                        'old_case': old_cid,
                        'old_ordinal': ord_num,
                        'new_case': target_cid,
                        'new_ordinal': ord_num,
                        'mapping_kind': mapping_kind,
                        **oblig,
                    })
                else:
                    errors.append(
                        f'unmapped_case: {old_cid}#{ord_num} ({variant}) was removed or changed '
                        'without a mapped running successor'
                    )

    ledger: Dict[str, object] = {
        'schema_version': 1,
        'base_sha': base_tree.sha,
        'head_sha': head_tree.sha,
        'diff': diff_entries,
        'exact_moves': exact_moves,
        'old_cases': old_cases,
        'new_cases': new_cases,
        'rows': rows,
        'errors': errors,
    }
    val_errs = validate_ledger(ledger)
    ledger['errors'] = sorted(set(errors + val_errs))
    return ledger


def validate_ledger(ledger: Dict[str, object]) -> List[str]:
    """Validate completeness, uniqueness, ordinals, variant tuples, and many-to-one rules."""
    errs: List[str] = []
    old_cases = ledger.get('old_cases', {})
    new_cases = ledger.get('new_cases', {})
    rows = ledger.get('rows', [])

    seen_old: Dict[Tuple[str, int, str], int] = {}
    targets: Dict[Tuple[str, int, str], List[Dict[str, object]]] = collections.defaultdict(list)

    for idx, row in enumerate(rows):
        oc = str(row.get('old_case', ''))
        nc = str(row.get('new_case', ''))
        oord = int(row.get('old_ordinal', 0))
        nord = int(row.get('new_ordinal', 0))
        var = str(row.get('variant', ''))

        old_key = (oc, oord, var)
        if old_key in seen_old:
            errs.append(f'duplicate_row: {oc}#{oord} ({var}) appears twice (rows {seen_old[old_key]} and {idx})')
        seen_old[old_key] = idx

        if oc not in old_cases:
            errs.append(f'unknown_old_case: row {idx} names missing old_case {oc}')
        else:
            valid_old = {int(s['ordinal']) for s in old_cases[oc].get('assertions', [])}
            if oord not in valid_old:
                errs.append(f'unknown_old_ordinal: row {idx} names missing {oc}#{oord}')

        if nc not in new_cases:
            errs.append(f'unknown_new_case: row {idx} names missing new_case {nc}')
        else:
            valid_new = {int(s['ordinal']) for s in new_cases[nc].get('assertions', [])}
            if nord not in valid_new:
                errs.append(f'unknown_new_ordinal: row {idx} names missing {nc}#{nord}')
            nc_obj = new_cases[nc]
            new_variants = {
                f'{fmt}:{ev}'
                for fmt in nc_obj.get('ambient_formats', [])
                for ev in (nc_obj.get('expected_variants') or ['default'])
            }
            if var and var not in new_variants:
                errs.append(
                    f'lost_variant_tuple: row {idx} maps {oc}#{oord} ({var}) to {nc}, '
                    f'which only has variants {sorted(new_variants)}'
                )

        targets[(nc, nord, var)].append(row)

    # Many-to-one check: permitted only when all obligation fields match identically
    for tkey, group in targets.items():
        if len(group) <= 1:
            continue
        first = {f: group[0].get(f) for f in OBLIGATION_FIELDS}
        for other in group[1:]:
            diff_fields = [f for f in OBLIGATION_FIELDS if other.get(f) != first[f]]
            if diff_fields:
                errs.append(
                    f'invalid_many_to_one: target {tkey[0]}#{tkey[1]} ({tkey[2]}) merges '
                    f'{group[0].get("old_case")}#{group[0].get("old_ordinal")} and '
                    f'{other.get("old_case")}#{other.get("old_ordinal")} with differing obligations '
                    f'{diff_fields}'
                )

    return sorted(set(errs))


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

    if not bad:
        print('case-ledger: selftest ok (7 cases)')
    return bad


def main(argv: List[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('--selftest', action='store_true')
    sub = ap.add_subparsers(dest='cmd')

    p_build = sub.add_parser('build', help='build a blob-bound ledger between base and head')
    p_build.add_argument('--repo', default='.')
    p_build.add_argument('--base', required=True)
    p_build.add_argument('--head', default='HEAD')
    p_build.add_argument('--mapping', default=None, help='JSON file with explicit mapping entries')
    p_build.add_argument('--dynamic-callers', default=None, help='JSON file mapping dynamic include sites to literal targets')
    p_build.add_argument('--out', default=None, help='write JSON ledger to FILE (default stdout)')

    p_val = sub.add_parser('validate', help='validate an existing JSON ledger')
    p_val.add_argument('--ledger', required=True)

    args = ap.parse_args(argv)
    if args.selftest:
        return selftest()
    if args.cmd == 'build':
        mapping = json.load(open(args.mapping, encoding='utf-8')) if args.mapping else None
        dyn = json.load(open(args.dynamic_callers, encoding='utf-8')) if args.dynamic_callers else None
        ledger = build_ledger(args.repo, args.base, args.head, explicit_mappings=mapping, dynamic_callers=dyn)
        payload = json.dumps(ledger, indent=2, sort_keys=True) + '\n'
        if args.out:
            os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
            with open(args.out, 'w', encoding='utf-8') as fh:
                fh.write(payload)
        else:
            sys.stdout.write(payload)
        if ledger['errors']:
            for err in ledger['errors']:
                print(f'case-ledger: {err}', file=sys.stderr)
            return 1
        return 0
    if args.cmd == 'validate':
        ledger = json.load(open(args.ledger, encoding='utf-8'))
        errs = validate_ledger(ledger)
        if errs:
            for err in errs:
                print(f'case-ledger: {err}', file=sys.stderr)
            return 1
        print('case-ledger: valid')
        return 0
    ap.print_help()
    return 2


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
