"""SQL include expansion and the assertions of SQL, TAP and isolation tests."""
from __future__ import annotations

import os
import re
from typing import Dict, List, Optional, Set, Tuple

from case_ledger.tree import TreeSnapshot, _sha256_text


SQL_INC_RE = re.compile(r'^\s*\\(i|ir)\s+(\S+)')
TAP_SOURCE_RE = re.compile(r'^\s*(?:source|\.)\s+["\']?([^"\'\s#]+)["\']?')
TAP_ASSERT_RE = re.compile(
    r'^\s*(?:ok|not_ok|is|isnt|like|unlike|cmp_ok|pass|fail|tap_ok|tap_is|check_eq|check_ok)\b'
)
ISO_PERM_RE = re.compile(r'^\s*permutation\b', re.I)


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
