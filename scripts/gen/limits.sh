#!/usr/bin/env bash
# The limit registry (src/core/limits.h): docs/LIMITS.md is generated from it, and the registry is checked against the sources. Needs python3, no PostgreSQL.
#
#   scripts/gen/limits.sh           check the registry, then write docs/LIMITS.md
#   scripts/gen/limits.sh --check   check the registry and that docs/LIMITS.md is the generated one (lint)
#
# The checks fail when
#   - an object-like macro of src/ named *_MAX_*, *_LIMIT*, *_ENTRIES, *_SLOTS, *_QUEUE or *_WORKERS is neither a row of the registry nor a line of scripts/gen/limits.allow (with its reason),
#   - a row names a macro that its file does not define, or a literal value that differs from the #define,
#   - a line of limits.allow names a macro that does not exist (or is registered),
#   - a sift_limit(id, MACRO) site names an unknown id or a macro other than the row's, or a row is hooked without a site (or the reverse),
#   - the defaults the SIFT_TESTING build reports (test/expected/core/limits_registry.out) differ from the values evaluated here.
# (Include guards, names ending in _H, are skipped.)
# Values are evaluated from the #define bodies (the few PostgreSQL constants they use are listed below), so a macro written with another
# PostgreSQL macro needs it added to CONST.
set -euo pipefail

cd "$(dirname "$0")/../.."
mode=${1:-write}
[[ $mode == write || $mode == --check || $mode == --inventory ]] || { echo "usage: $0 [--check|--inventory]" >&2; exit 2; }
exec python3 -I - "$mode" <<'PY'
import json
import os
import re
import sys
sys.dont_write_bytecode = True
sys.path.insert(0, 'scripts/gen')
from limits_layout import CONST, OFFSETOF, SIZEOF
from bounds import inventory, markdown, registry, render
from lib import err, errors, exit_on_errors, read, split_args, strip_comments

mode = sys.argv[1]
ROOT = os.getcwd()
INC = os.path.join(ROOT, 'include')
PG_INC = os.path.join(ROOT, 'postgres', 'include')
LIMIT_NAME = re.compile(r'_MAX_|_LIMIT|_ENTRIES$|_SLOTS$|_QUEUE$|_WORKERS$')


# ---- the sources: every #define, the sift_limit() sites ----
sources = {}
defs = {}      # name -> [(file, line, body, function-like)]
sites = []     # (file, line, id, macro text)
for base_dir in (INC, PG_INC, os.path.join(ROOT, 'postgres')):
  for dirpath, _, files in os.walk(base_dir):
    if base_dir == os.path.join(ROOT, 'postgres') and dirpath.startswith(PG_INC):
        continue
    for fn in sorted(files):
        if not fn.endswith(('.c', '.h')):
            continue
        path = os.path.join(dirpath, fn)
        rel = os.path.relpath(path, base_dir) if base_dir in (INC, PG_INC) else os.path.relpath(path, ROOT)
        text = strip_comments(read(path))
        sources[rel] = text
        lines = text.split('\n')
        i = 0
        while i < len(lines):
            start = i
            line = lines[i]
            while line.rstrip().endswith('\\') and i + 1 < len(lines):
                i += 1
                line = line.rstrip()[:-1] + ' ' + lines[i]
            i += 1
            m = re.match(r'\s*#\s*define\s+(\w+)(\()?\s*(.*)$', line)
            if m:
                defs.setdefault(m.group(1), []).append((rel, start + 1, m.group(3).strip(), bool(m.group(2))))
        if rel not in ('core/limits.h', 'core/bounds_eval.h'):
            for m in re.finditer(r'\bsift_limit(?:_or)?\(\s*(\w+)\s*,\s*([^;]*?)\)', text):
                sites.append((rel, text.count('\n', 0, m.start()) + 1, m.group(1), m.group(2).strip(), m.group(0).startswith('sift_limit_or')))

RUST = os.path.join(ROOT, 'rust')
rust_defs = {}
rust_indirect_sites = []
if os.path.isdir(RUST):
    for dirpath, _, files in os.walk(RUST):
        for fn in sorted(files):
            if not fn.endswith('.rs'):
                continue
            path = os.path.join(dirpath, fn)
            rel = os.path.relpath(path, ROOT)
            text = strip_comments(read(path))
            for m in re.finditer(r'^[ \t]*(?:pub(?:\([^)]*\))?[ \t]+)?const[ \t]+([A-Z][A-Z0-9_]*)[ \t]*:[^=]+=[ \t]*([^;]+);', text, re.M):
                rust_defs.setdefault(m.group(1), []).append((rel, text.count('\n', 0, m.start()) + 1, m.group(2).strip(), False))
            for m in re.finditer(r'\b(?:host_limit|opt_limit|f1_limit|f1_limit_get|sift_host_limit_get|sift_r3_f1_limit_get|limit_get|limit_of|limit_or|test_limit)\(\s*(?:c"(\w+)"|b"(\w+)\\0")', text):
                rid = m.group(1) or m.group(2)
                sites.append((rel, text.count('\n', 0, m.start()) + 1, rid, '', True))
            if re.search(r'\b(?:sift_host_limit_get|limit_or)\(', text):
                for m in re.finditer(r'(?:=>\s*(?:Some\()?|\{\s*)c"([a-z][a-z0-9_]+)"', text):
                    rust_indirect_sites.append((rel, text.count('\n', 0, m.start()) + 1, m.group(1), '', True))


def ev(expr, rel, depth=0):
    if depth > 12:
        raise ValueError('macro nesting too deep')
    e = re.sub(r'\b\d[\d_]*\d\b', lambda m: m.group(0).replace('_', ''), expr)
    e = re.sub(r'\bUINT64CONST\s*\(', '(', e)
    e = re.sub(r'\boffsetof\(\s*(\w+)\s*,\s*([\w.]+)\s*\)', lambda m: str(OFFSETOF[m[1], m[2]]), e)
    e = re.sub(r'\bsizeof\s*\(\s*(%s)\s*\)' % '|'.join(SIZEOF), lambda m: str(SIZEOF[m.group(1)]), e)
    e = re.sub(r'\bMAXALIGN\(([^()]*)\)', r'((\1 + 7) & ~7)', e)
    e = re.sub(r'\(\s*(?:Size|uint32|uint64|int64|int|unsigned|long|double)\s*\)', '', e)
    e = re.sub(r'\bi32::MAX\b', str(0x7FFFFFFF), e)
    e = re.sub(r'\bas\s+(?:usize|u64|u32|i64|i32)\b', '', e)
    e = re.sub(r'\b(0[xX][0-9a-fA-F]+|\d+)[uUlL]+\b', r'\1', e)
    e = re.sub(r'\bM(in|ax)\(', lambda m: 'm' + m.group(1) + '(', e)
    e = e.replace('/', '//')

    def sub(m):
        name = m.group(0)
        if name in ('min', 'max'):
            return name
        if name in CONST:
            return str(CONST[name])
        pool = rust_defs if rel.startswith('rust/') else defs
        cands = [d for d in pool.get(name, []) if not d[3]]
        same = [d for d in cands if d[0] == rel]
        pick = same or cands
        if not pick or len({d[2] for d in pick}) != 1:
            raise ValueError('cannot evaluate %s (add it to CONST of scripts/gen/limits.sh)' % name)
        return '(' + str(ev(pick[0][2], pick[0][0], depth + 1)) + ')'
    e = re.sub(r'\b[A-Za-z_]\w*\b', sub, e)
    v = eval(e, {'__builtins__': {}}, {'min': min, 'max': max})
    return int(v)


# ---- the registry ----
def unq(s):
    return s[1:-1].replace('\\"', '"')


hdr = strip_comments(read(os.path.join(INC, 'core', 'limits.h')))
block = hdr[hdr.index('#define SIFT_LIMITS(X)'):]
block = block[:block.index('\n\n')].replace('\\\n', ' ')
block = block[len('#define SIFT_LIMITS(X)'):]
rows = []
pos = 0
while True:
    k = block.find('X(', pos)
    if k < 0:
        break
    j, depth = k + 2, 1
    while depth:
        c = block[j]
        if c == '"':
            j += 1
            while block[j] != '"':
                j += 2 if block[j] == '\\' else 1
        elif c == '(':
            depth += 1
        elif c == ')':
            depth -= 1
        j += 1
    a = split_args(block[k + 2:j - 1])
    if len(a) != 9:
        err('limits.h: a row has %d columns, not 9: %s' % (len(a), a[0]))
    else:
        rows.append(dict(id=a[0], macro=unq(a[1]), file=unq(a[2]), value=a[3], unit=unq(a[4]), what=unq(a[5]), beh=unq(a[6]),
                         setting=unq(a[7]), hooked=int(a[8])))
    pos = j

ids = [r['id'] for r in rows]
id_set = set(ids)
sites.extend(s for s in rust_indirect_sites if s[2] in id_set)
for r in rows:
    if ids.count(r['id']) > 1:
        err('limits.h: id %s is twice in the registry' % r['id'])
    try:
        r['v'] = ev(r['value'], r['file'])
    except Exception as ex:
        err('limits.h: %s: %s' % (r['id'], ex))
        r['v'] = 0
    if r['file'].startswith(('rust/', 'postgres/', 'include/')):
        target_path = os.path.join(ROOT, r['file'])
    elif os.path.exists(os.path.join(INC, r['file'])):
        target_path = os.path.join(INC, r['file'])
    else:
        target_path = os.path.join(PG_INC, r['file'])
    if r['macro'] != '-':
        pool = rust_defs if r['file'].startswith('rust/') else defs
        d = [d for d in pool.get(r['macro'], []) if d[0] == r['file'] and not d[3]]
        if not d:
            err('limits.h: %s: %s is not defined in %s' % (r['id'], r['macro'], r['file'] if r['file'].startswith('rust/') else 'src/' + r['file']))
        else:
            try:
                if ev(d[0][2], r['file']) != r['v']:
                    err('limits.h: %s: the value %s differs from #define %s %s of %s' % (r['id'], r['value'], r['macro'], d[0][2], r['file']))
            except Exception as ex:
                err('limits.h: %s: %s' % (r['id'], ex))
    elif not os.path.exists(target_path):
        err('limits.h: %s: %s does not exist' % (r['id'], r['file'] if r['file'].startswith('rust/') else 'src/' + r['file']))

# ---- every limit macro has a row or a reason ----
registered = {r['macro'] for r in rows if r['macro'] != '-'}
allow = {}
for n, line in enumerate(read(os.path.join(ROOT, 'scripts', 'gen', 'limits.allow')).split('\n'), 1):
    if not line.strip() or line.startswith('#'):
        continue
    name, _, why = line.partition('\t')
    if not why.strip():
        err('limits.allow:%d: %s has no reason (NAME, a tab, the reason)' % (n, name))
    if name in registered:
        err('limits.allow:%d: %s is a row of the registry' % (n, name))
    if not [d for d in defs.get(name, []) if not d[3] and not d[0].startswith('rust/')]:
        err('limits.allow:%d: %s is not defined in src/' % (n, name))
    allow[name] = why
for name, ds in sorted(defs.items()):
    c_ds = [d for d in ds if not d[3] and not d[0].startswith('rust/')]
    if LIMIT_NAME.search(name) and not name.endswith('_H') and name not in registered and name not in allow and c_ds:
        d = c_ds[0]
        err('src/%s:%d: %s is not in the registry: add a row to SIFT_LIMITS (src/core/limits.h), or a line with its reason to scripts/gen/limits.allow' % (d[0], d[1], name))

# ---- the sites that can be lowered ----
by_id = {r['id']: r for r in rows}
try:
    phases = registry(by_id, sources)
    schema, outputs = render(phases, by_id)
except ValueError as e:
    err(str(e))
exit_on_errors('limits: ')
for m in re.finditer(r'\bsift_limit\((\w+), (\w+)\)', outputs['postgres/include/core/bounds_eval.h']):
    sites.append(('core/bounds_eval.h', 1, m[1], m[2], False))
seen = set()
for rel, line, rid, mac, is_or in sites:
    r = by_id.get(rid)
    if r is None:
        err('src/%s:%d: sift_limit(%s, ...) is not a row of the registry' % (rel, line, rid))
        continue
    seen.add(rid)
    if not is_or and r['macro'] != '-' and mac != r['macro']:
        err('src/%s:%d: sift_limit(%s, %s): the row says %s' % (rel, line, rid, mac, r['macro']))
for r in rows:
    if r['hooked'] and r['id'] not in seen:
        err('limits.h: %s is hooked but no site reads it through sift_limit()' % r['id'])
    if not r['hooked'] and r['id'] in seen:
        err('limits.h: %s has a sift_limit() site but its row is not hooked' % r['id'])

# ---- the C side: the defaults the testing build reports are the values evaluated here ----
exp = os.path.join(ROOT, 'test', 'expected', 'core', 'limits_registry.out')
c_vals = {}
for line in read(exp).split('\n'):
    f = [x.strip() for x in line.split('|')]
    if len(f) == 5 and f[2].isdigit() and f[0] in by_id:
        if f[1] != by_id[f[0]]['macro']:
            err('test/expected/core/limits_registry.out: %s macro is %s but limits.h specifies %s' %
                (f[0], f[1], by_id[f[0]]['macro']))
        c_vals[f[0]] = int(f[2])
for r in rows:
    if r['id'] not in c_vals:
        err('test/expected/core/limits_registry.out: %s is not listed (run the test and accept its output)' % r['id'])
    elif c_vals[r['id']] != r['v']:
        err('test/expected/core/limits_registry.out: %s is %d in the build but %d by scripts/gen/limits.sh' % (r['id'], c_vals[r['id']], r['v']))

# ---- docs/LIMITS.md ----
AREAS = [('agg', 'Aggregate pushdown (`src/agg`)'), ('col', 'Column index (`src/col`)'),
         ('core', 'Search index, storage and queries (`src/core`, `src/bm25`)'), ('table', '`sift_table` (`src/table`)')]


def area(r):
    f = r['file']
    if f.startswith('rust/'):
        if '/seg_write/' in f or '/col_' in f or '/f2_' in f:
            return 'col'
        if '/agg' in f:
            return 'agg'
        if '/table' in f or '/tbl' in f:
            return 'table'
        return 'core'
    d = f.split('/')[0]
    if d == 'host_pg':
        return 'agg' if 'agg' in f else 'core'
    return 'core' if d == 'bm25' else d


def num(r):
    v = r['v']
    s = '{:,}'.format(v)
    if r['unit'] in ('bytes', 'kB') and v >= 1024:
        b = v * (1024 if r['unit'] == 'kB' else 1)
        for p, u in ((30, 'GiB'), (20, 'MiB'), (10, 'KiB')):
            if b >= 1 << p:
                s += ' (%s%g %s)' % ('' if b % (1 << p) == 0 else '~', b / (1 << p), u)
                break
    return s


def gen():
    o = ['# Limits', '',
         'Generated by `scripts/gen/limits.sh` from `SIFT_LIMITS` in `src/core/limits.h`; do not edit by hand.',
         '"Normal plan" means PostgreSQL executes its native plan with identical results (`sift.explain_why()` names the slug). PostgreSQL limits (1 GB per datum, 1,600 columns) also apply.',
         'In testing builds (`SIFT_TESTING=1`), `SET sift.test_limits = \'id=value,...\'` lowers hooked limits and `sift._test_limits()` lists all limits and active values.', '']
    for key, title in AREAS:
        rs = [r for r in rows if area(r) == key]
        if not rs:
            continue
        o += ['## ' + title, '', '| Limit | Default | At the limit | Tuned by | Source |', '|---|---|---|---|---|']
        for r in rs:
            src = '`%s`' % r['file'] + (' `%s`' % r['macro'] if r['macro'] != '-' else '')
            ch = '`%s`' % r['setting'] if r['setting'] != '-' else '—'
            val = '%s %s' % (num(r), r['unit']) if r['unit'] and r['unit'] != '-' else num(r)
            o.append('| %s | `%s` | %s | %s | %s |' % (r['what'], val, r['beh'], ch, src))
        o.append('')
    return '\n'.join(o)


exit_on_errors('limits: ')
if mode == '--inventory':
    print(json.dumps(dict(schema, modules=inventory(phases, sources)), indent=2))
    sys.exit(0)
outputs['docs/LIMITS.md'] = gen() + '\n' + markdown(schema)
for path, content in outputs.items():
    if mode == '--check':
        if not os.path.exists(path) or read(path) != content:
            err(path + ' is stale: run scripts/gen/limits.sh')
    elif not os.path.exists(path) or read(path) != content:
        with open(path, 'w', encoding='utf-8') as f:
            f.write(content)
exit_on_errors('limits: ')
print('limits: ok, %d limits registered, %d macros with a reason to have no row' % (len(rows), len(allow)))
PY
