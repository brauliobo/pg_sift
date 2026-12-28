# Options read from C sources: DefineCustom*Variable(), add_*_reloption(), and the sift_table option name arrays (src/table/f2/options.c).
# An option is deprecated when its source says so: a sift_col description that starts with 'Format 1 only (deprecated' or 'Deprecated', a
# sift_table option of sift_tbl_f2_hidden_option_names[], or a name of DIAGNOSTIC (the BM25 options that exist for diagnostics, not for tuning).
import csv
import functools
import glob
import json
import math
import os
import re
import subprocess
import sys
sys.dont_write_bytecode = True
sys.path.insert(0, 'scripts/gen')
from lib import call_end, esc, norm, read, split_args, strip_comments, testing_lines

mode = sys.argv[1]
ROOT = os.getcwd()
CONST = {'INT_MAX': 2147483647, 'INT_MIN': -2147483648, 'MAX_KILOBYTES': 2147483647, 'true': 1, 'false': 0}
KIND_AM = {'maint_relopt_kind': ('sift', 'sift_col', 'sift_proj', 'sift_preagg', 'sift_scope'), 'sift_relopt_kind': 'sift', 'col_relopt_kind': 'sift_col', 'derived_relopt_kind': ('sift_proj', 'sift_preagg', 'sift_scope'), 'proj_relopt_kind': 'sift_proj', 'preagg_relopt_kind': 'sift_preagg', 'scope_relopt_kind': 'sift_scope', 'stub_relopt_kind': None}
FILE_KIND_AM = {
    ('postgres/buf/derived/rel.c', 'kind'): 'sift_preagg',
    ('postgres/buf/derived/rel.c', 'k'): ('sift_proj', 'sift_preagg', 'sift_scope'),
    ('postgres/buf/scope/options.c', 'kind'): 'sift_scope',
    ('postgres/buf/tier/gbuf.c', 'kind'): 'sift_proj',
    ('core_entry_pg_ops_ext.rs', 'k'): 'sift',
    ('entry_pg_ops_ext.rs', 'k'): 'sift',
    ('catalog_callbacks.rs', 'k'): 'sift',
}
APPLIES = ['all', 'BM25', 'sift_col', 'sift_table', 'sift_proj', 'sift_preagg', 'sift_scope']
DIAGNOSTIC = {'sift(build_segments)'}
DEPRECATED_PREFIX = ('Format 1 only (deprecated', 'Deprecated')
TBL_KINDS = {
    'OPT_L0': 'int', 'OPT_SCALE': 'real', 'OPT_TEXT': 'string', 'OPT_BOOL': 'bool', 'OPT_PCT': 'int', 'OPT_KB': 'int', 'OPT_MB': 'int',
    'OptKind::L0': 'int', 'OptKind::Scale': 'real', 'OptKind::Text': 'string', 'OptKind::Bool': 'bool', 'OptKind::Pct': 'int', 'OptKind::Kb': 'int', 'OptKind::Mb': 'int',
}
TBL_SRC = 'rust/crates/sift-table-f2/src/options.rs'
COL_RELOPTS_SRC = 'rust/crates/sift-pg-table/src/col_am/relopts.rs'
CTX = {'PGC_USERSET': 'session', 'PGC_SUSET': 'superuser', 'PGC_SIGHUP': 'reload', 'PGC_POSTMASTER': 'restart', '2': 'reload', '5': 'superuser', '6': 'session'}
ARGS = {'Bool': ['name', 'short', 'long', 'var', 'default', 'ctx', 'flags'],
        'Int': ['name', 'short', 'long', 'var', 'default', 'lo', 'hi', 'ctx', 'flags'],
        'Real': ['name', 'short', 'long', 'var', 'default', 'lo', 'hi', 'ctx', 'flags'],
        'String': ['name', 'short', 'long', 'var', 'default', 'ctx', 'flags'],
        'Enum': ['name', 'short', 'long', 'var', 'default', 'members', 'ctx', 'flags']}
RUST_FIELDS = {'default': 'boot', 'lo': 'min', 'hi': 'max'}
RUST_GUC_ARGS = {
    'bool': ['name', 'short', 'long', 'var', 'default', 'ctx', 'check', 'assign'],
    'int': ['name', 'short', 'long', 'var', 'default', 'lo', 'hi', 'ctx', 'flags', 'check', 'assign'],
    'enum': ['name', 'short', 'long', 'var', 'default', 'members', 'ctx'],
    'user': ['name', 'short', 'var'],
}
RELARGS = {'int': ['kind', 'name', 'short', 'default', 'lo', 'hi', 'lock'], 'real': ['kind', 'name', 'short', 'default', 'lo', 'hi', 'lock'],
           'bool': ['kind', 'name', 'short', 'default', 'lock'], 'string': ['kind', 'name', 'short', 'default', 'check', 'lock'],
           'str': ['kind', 'name', 'short', 'check', 'lock'],
           'enum': ['kind', 'name', 'short', 'members', 'default', 'detail', 'lock']}


def string(a):
    s = a.strip()
    if s in ('NULL', 'None', 'ptr::null()', 'ptr::null_mut()'):
        return ''
    return ''.join(re.sub(r'\\(.)', r'\1', m) for m in re.findall(r'"((?:\\.|[^"\\])*)"', s))


def rust_testing_lines(text):
    """Line numbers inside #[cfg(feature = "testing")] blocks or statements in Rust sources."""
    out = set()
    lines = text.split('\n')
    i, n = 0, len(lines)
    while i < n:
        if re.search(r'#\[cfg\(feature\s*=\s*"testing"\)\]', lines[i]):
            i += 1
            while i < n and not lines[i].strip():
                i += 1
            if i >= n:
                break
            depth = 0
            started_brace = False
            while i < n:
                out.add(i + 1)
                for ch in lines[i]:
                    if ch == '{':
                        depth += 1
                        started_brace = True
                    elif ch == '}':
                        depth -= 1
                if started_brace and depth <= 0:
                    i += 1
                    break
                if not started_brace and lines[i].rstrip().endswith(';'):
                    i += 1
                    break
                i += 1
        else:
            i += 1
    return out


def named_args(args, order):
    """The values of a call that packs its arguments in one struct literal, in the order a positional call lists them."""
    m = re.fullmatch(r'\w+\s*\{(.*)\}', args[0].strip(), re.S) if len(args) == 1 else None
    if not m:
        return args
    fields = dict(re.fullmatch(r'(\w+)\s*:\s*(.*)', a.strip(), re.S).groups() for a in split_args(m.group(1)) if a.strip())
    return [fields[RUST_FIELDS.get(k, k)] for k in order if RUST_FIELDS.get(k, k) in fields]


def collect(srcs):
    """srcs: {path: text} -> (options, errors)."""
    errors, defs, texts = [], {}, {}
    for path, raw in sorted(srcs.items()):
        texts[path] = strip_comments(raw)
        if path.endswith('.rs'):
            for m in re.finditer(r'^[ \t]*(?:pub(?:\([^)]*\))?[ \t]+)?const[ \t]+([A-Z][A-Z0-9_]*)[ \t]*:[^=]+=[ \t]*([^;]+);', texts[path], re.M):
                rhs = m.group(2).strip()
                if '::' not in rhs or rhs in ('i32::MAX', 'i32::MIN'):
                    defs.setdefault(m.group(1), []).append((path, rhs))
        else:
            for m in re.finditer(r'^[ \t]*#[ \t]*define[ \t]+(\w+)[ \t]+(.*(?:\\\n.*)*)$', texts[path], re.M):
                defs.setdefault(m.group(1), []).append((path, m.group(2).replace('\\\n', ' ').strip()))

    def ev(expr, path, depth=0):
        e = expr.replace('i32::MAX', 'INT_MAX').replace('i32::MIN', 'INT_MIN')
        e = re.sub(r'\s+as\s+(?:c_int|i32|u32|i64|u64|usize|isize|f64)\b', '', e)
        e = re.sub(r'\b\d[\d_]*\d\b', lambda m: m.group(0).replace('_', ''), e)
        e = re.sub(r'\bUINT64CONST\s*\(', '(', e)
        e = re.sub(r'\(\s*(?:Size|uint32|uint64|int64|int|unsigned|long|double)\s*\)', '', e)
        e = re.sub(r'\b(0[xX][0-9a-fA-F]+|\d+)[uUlL]+\b', r'\1', e)
        if '.' not in e:
            e = e.replace('/', '//')

        def sub(m):
            name = m.group(0)
            if name in CONST:
                return str(CONST[name])
            pick = [d for d in defs.get(name, []) if d[0] == path] or defs.get(name, [])
            if depth > 10 or not pick or len({d[1] for d in pick}) != 1:
                raise ValueError('cannot evaluate %s (add it to CONST of scripts/gen/options/sources.py)' % name)
            return '(%s)' % ev(pick[0][1], pick[0][0], depth + 1)
        return eval(re.sub(r'\b[A-Za-z_]\w*\b', sub, e), {'__builtins__': {}}, {})

    def enum_labels(var, path):
        var = re.sub(r'\.as_ptr\(\)$', '', var.strip())
        search_paths = [path] + [p for p in texts if p != path]
        for p in search_paths:
            t = texts[p]
            m = re.search(r'\b%s\[\]\s*=\s*\{(.*?)\s*\};' % re.escape(var), t, re.S)
            if m:
                return [(g[0], g[1].strip(), g[2].strip() == 'true') for g in re.findall(r'\{\s*"([^"]*)"\s*,\s*([^,}]+?)\s*(?:,\s*(\w+)\s*)?\}', m.group(1))]
            m = re.search(r'\b%s\s*:\s*\[\s*Pg(?:ConfigEnumEntry|ReloptEnumEltDef)\s*;\s*\d+\s*\]\s*=\s*\[(.*?)\];' % re.escape(var), t, re.S)
            if m:
                rows = re.findall(r'PgConfigEnumEntry\s*\{\s*name\s*:\s*c"([^"]*)"\.as_ptr\(\)\s*,\s*val\s*:\s*([^,}]+?)\s*,\s*hidden\s*:\s*(\w+)', m.group(1))
                if rows:
                    return [(g[0], g[1].strip(), g[2].strip() == 'true') for g in rows]
                rows = re.findall(r'PgReloptEnumEltDef\s*\{\s*string_val\s*:\s*c"([^"]*)"\.as_ptr\(\)\s*,\s*symbol_val\s*:\s*([^,}]+?)\s*,?\s*\}', m.group(1))
                if rows:
                    return [(g[0], g[1].strip(), False) for g in rows]
        return None

    opts = []
    for path, text in texts.items():
        is_rs = path.endswith('.rs')
        calls = [(m.start(), m.end() - 1, 'guc', m.group(1)) for m in re.finditer(r'\bDefineCustom(Bool|Int|Real|String|Enum)Variable\(', text)]
        calls += [(m.start(), m.end() - 1, 'guc', 'Enum') for m in re.finditer(r'\bsift_host_enum_option\(', text) if not text[:m.start()].rstrip().endswith('define')]
        calls += [(m.start(), m.end() - 1, 'rel', m.group(1)) for m in re.finditer(r'\badd_(int|real|bool|string|enum)_reloption\(', text)]
        if is_rs:
            for kind, pattern in (('rs_guc', r'guc_(bool|int|enum|user)'), ('rs_rel', r'relopt_(bool|int|real|str)')):
                for m in re.finditer(r'\b(?:fn\s+)?' + pattern + r'\(', text):
                    if not m[0].startswith('fn'):
                        calls.append((m.start(), m.end() - 1, kind, m[1]))
            for m in re.finditer(r'\bsift_register_relopt_(enum)\(', text):
                calls.append((m.start(), m.end() - 1, 'rs_rel', m[1]))
            # Rust SiftCorePgReq core_op(2, ...) real GUC and core_op(10, ...) enum reloption
            for m in re.finditer(r'let\s+mut\s+(\w+)\s*=\s*SiftCorePgReq::default\(\);(.*?)core_op\(\s*(2|10)\s*,\s*&mut\s+\1\s*\);', text, re.S):
                var, blk, op_id = m.group(1), m.group(2), int(m.group(3))
                line = text.count('\n', 0, m.start()) + 1
                where = '%s:%d' % (path, line)
                p0 = re.search(r'\b%s\.p\[0\]\s*=\s*c"((?:\\.|[^"\\])*)"' % re.escape(var), blk)
                p1 = re.search(r'\b%s\.p\[1\]\s*=\s*c"((?:\\.|[^"\\])*)"' % re.escape(var), blk)
                if not p0 or not p1:
                    continue
                rname, rshort = string('"' + p0.group(1) + '"'), norm(string('"' + p1.group(1) + '"'))
                if op_id == 2:
                    f64s = re.search(r'\b%s\.f64s\s*=\s*\[([^,\]]+),\s*([^\]]+)\]' % re.escape(var), blk)
                    hi_m = re.search(r'\b%s\.i64s\[0\]\s*=\s*([^;]+);' % re.escape(var), blk)
                    ctx_m = re.search(r'\b%s\.i32s\[0\]\s*=\s*([^;]+);' % re.escape(var), blk)
                    if f64s and hi_m and ctx_m:
                        opts.append(dict(kind='guc', type='real', where=where, testing=rname.startswith('sift.test_'),
                                         name=rname, key=rname, short=rshort, long='', unit='',
                                         ctx=CTX.get(ctx_m.group(1).strip(), ''),
                                         default=ev(f64s.group(1).strip(), path),
                                         lo=ev(f64s.group(2).strip(), path),
                                         hi=ev(hi_m.group(1).strip(), path),
                                         am=None, members=None, status='active'))
                elif op_id == 10:
                    p2 = re.search(r'\b%s\.p\[2\]\s*=\s*(\w+)\.as_ptr\(\)' % re.escape(var), blk)
                    kind_m = re.search(r'\b%s\.u32s\[0\]\s*=\s*(\w+);' % re.escape(var), blk)
                    if p2 and kind_m:
                        am = FILE_KIND_AM.get((path, kind_m.group(1))) or FILE_KIND_AM.get((os.path.basename(path), kind_m.group(1))) or KIND_AM.get(kind_m.group(1))
                        labels = enum_labels(p2.group(1), path)
                        if am and labels:
                            dflt_m = re.search(r'\b%s\.i32s\[0\]\s*=\s*([^;]+);' % re.escape(var), blk)
                            dval = dflt_m.group(1).strip() if dflt_m else '0'
                            opts.append(dict(kind='rel', type='enum', where=where, testing=False,
                                             name=rname, short=rshort, long='', unit='', ctx='',
                                             lo=None, hi=None, am=am, key='%s(%s)' % (am, rname),
                                             members=[l for l, _, h in labels if not h],
                                             default=next((l for l, c, _ in labels if c == dval), None),
                                             status='active'))
        if not calls:
            continue
        tl = rust_testing_lines(text) if is_rs else testing_lines(text)
        for start, op, what, t in calls:
            line = text.count('\n', 0, start) + 1
            where = '%s:%d' % (path, line)
            a = split_args(text[op + 1:call_end(text, op)])
            if what == 'rs_guc':
                a = named_args(a, RUST_GUC_ARGS[t])
            is_rel = what in ('rel', 'rs_rel')
            if not is_rel and (not a or not a[0].startswith(('"', 'c"'))):
                continue
            if is_rel and (len(a) < 2 or not a[1].startswith(('"', 'c"'))):
                continue
            try:
                if what == 'guc' and text.startswith('sift_host_enum_option', start):
                    a = dict(zip(['name', 'short', 'long', 'var', 'default', 'members'], a))
                    a['ctx'], a['flags'] = 'PGC_USERSET', ''
                elif what == 'guc':
                    a = dict(zip(ARGS[t], a))
                elif what == 'rs_guc':
                    a = dict(zip(RUST_GUC_ARGS[t], a))
                    if t == 'user':
                        a['default'], a['ctx'], a['flags'], t = 'true', 'PGC_USERSET', '', 'bool'
                    else:
                        a.setdefault('flags', '')
                elif what == 'rs_rel':
                    if t == 'enum':
                        a[3] = a[3].removesuffix('.cast_mut()')
                        a.insert(4, '0')
                    a = dict(zip(RELARGS[t], a))
                    if t == 'str':
                        a['default'], t = '""', 'string'
                else:
                    a = dict(zip(RELARGS[t], a))
                kind_norm = 'rel' if is_rel else 'guc'
                o = dict(kind=kind_norm, type=t.lower(), where=where, testing=line in tl or string(a['name']).startswith('sift.test_'),
                         name=string(a['name']), short=norm(string(a['short'])), long=norm(string(a.get('long', 'NULL'))),
                         unit='', ctx=CTX.get(a.get('ctx', '').strip(), ''), lo=None, hi=None, am=None, members=None, status='active')
                if is_rel:
                    kname = a['kind'].strip()
                    if (path, kname) in FILE_KIND_AM:
                        ams = FILE_KIND_AM[(path, kname)]
                    elif (os.path.basename(path), kname) in FILE_KIND_AM:
                        ams = FILE_KIND_AM[(os.path.basename(path), kname)]
                    elif kname in KIND_AM:
                        ams = KIND_AM[kname]
                    else:
                        errors.append('%s: add_%s_reloption(%s, ...): unknown reloption kind' % (where, t, a['kind']))
                        continue
                    if ams is None:
                        continue
                else:
                    o['key'] = o['name']
                    um = re.search(r'GUC_UNIT_(\w+)', a['flags'])
                    o['unit'] = {'KB': 'kB', 'MB': 'MB', 'MS': 'ms'}.get(um.group(1), um.group(1).lower()) if um else ''
                if o['type'] == 'enum':
                    labels = enum_labels(a['members'], path)
                    if labels is None:
                        errors.append('%s: enum labels %s not found' % (where, a['members']))
                        continue
                    o['members'] = [l for l, _, hidden in labels if not hidden]
                    o['default'] = next((l for l, c, _ in labels if c == a['default'].strip()), None)
                    if o['default'] is None:
                        errors.append('%s: default %s of %s not in enum labels' % (where, a['default'], o['name']))
                elif o['type'] == 'string':
                    o['default'] = string(a['default'])
                elif o['type'] == 'bool':
                    o['default'] = bool(ev(a['default'], path))
                else:
                    o['default'] = ev(a['default'], path)
                    o['lo'], o['hi'] = ev(a['lo'], path), ev(a['hi'], path)
                if is_rel:
                    for am in ams if isinstance(ams, tuple) else (ams,):
                        opts.append(dict(o, am=am, key='%s(%s)' % (am, o['name'])))
                else:
                    opts.append(o)
            except (ValueError, KeyError, TypeError, SyntaxError, NameError) as ex:
                errors.append('%s: %s' % (where, ex))

    # Rust-defined sift_col reloptions (COL_RELOPTS in col_am_relopts.rs, enum labels in host_pg/col_am_meta.c)
    col_rs_path = next((p for p, t in texts.items() if p.endswith('.rs') and 'COL_RELOPTS' in t and 'r_int(' in t), COL_RELOPTS_SRC)
    col_rs = texts.get(col_rs_path, '')
    if col_rs:
        col_enum_map = {}
        meta_path = next((p for p in ('postgres/am/col/predicates.c', 'host_pg/col_am_meta.c', 'col/am/meta_pg.c') if p in texts), 'col/am/meta_pg.c')
        meta_c = texts.get(meta_path, '')
        for m in re.finditer(r'case\s+(\d+)\s*:\s*add_enum_reloption\(([^;]+)\);', meta_c):
            ea = split_args(m.group(2))
            if len(ea) >= 5:
                col_enum_map[int(m.group(1))] = (ea[3].strip(), ea[4].strip())
        if not col_enum_map:
            for m in re.finditer(r'add_enum_reloption\(([^;]+?)\)', meta_c):
                ea = split_args(m.group(1))
                if len(ea) >= 5:
                    t1 = re.match(r'kind\s*==\s*(\d+)\s*\?\s*(\w+)\s*:\s*(\w+)', ea[3].strip())
                    t2 = re.match(r'kind\s*==\s*(\d+)\s*\?\s*(\w+)\s*:\s*(\w+)', ea[4].strip())
                    if t1 and t2 and t1.group(1) == t2.group(1):
                        k = int(t1.group(1))
                        col_enum_map[k] = (t1.group(2), t2.group(2))
                        col_enum_map[k + 1] = (t1.group(3), t2.group(3))
        arr_m = re.search(r'COL_RELOPTS\s*:[^=]+=\s*&\[(.*?)\n\];', col_rs, re.S)
        if arr_m:
            body, base_off = arr_m.group(1), arr_m.start(1)
            for m in re.finditer(r'\br_(int|real|bool|str|enum)\s*\(', body):
                kind_r = m.group(1)
                op = base_off + m.end() - 1
                line = col_rs.count('\n', 0, base_off + m.start()) + 1
                where = '%s:%d' % (col_rs_path, line)
                a = split_args(col_rs[op + 1:call_end(col_rs, op)])
                try:
                    t = {'str': 'string'}.get(kind_r, kind_r)
                    if kind_r == 'enum':
                        ecase, rname, rdesc = int(a[0]), string(a[1]), norm(string(a[2]))
                    else:
                        rname, rdesc = string(a[0]), norm(string(a[1]))
                    o = dict(kind='rel', type=t, where=where, testing=False, name=rname, short=rdesc, long='',
                             unit='', ctx='', lo=None, hi=None, am='sift_col', key='sift_col(%s)' % rname,
                             members=None, status='active')
                    if kind_r == 'enum':
                        if ecase not in col_enum_map:
                            errors.append('%s: enum case %d not found in %s' % (where, ecase, meta_path))
                            continue
                        evar, edef = col_enum_map[ecase]
                        labels = enum_labels(evar, meta_path)
                        if labels is None:
                            errors.append('%s: enum labels %s not found' % (where, evar))
                            continue
                        o['members'] = [l for l, _, hidden in labels if not hidden]
                        o['default'] = next((l for l, c, _ in labels if c == edef), None)
                    elif kind_r == 'str':
                        o['default'] = string(a[2])
                    elif kind_r == 'bool':
                        o['default'] = bool(ev(a[2], col_rs_path))
                    else:
                        o['default'] = ev(a[2], col_rs_path)
                        o['lo'], o['hi'] = ev(a[3], col_rs_path), ev(a[4], col_rs_path)
                    opts.append(o)
                except (ValueError, KeyError, TypeError, SyntaxError, NameError, IndexError) as ex:
                    errors.append('%s: %s' % (where, ex))

    guc_by_name = {o['name']: o for o in opts if o['kind'] == 'guc'}
    tbl_text = texts.get(TBL_SRC, '')

    def tbl_array(var):
        m = re.search(r'\b%s\b[^=]*=\s*\[(.*?)\];' % var, tbl_text, re.S)
        if not m:
            errors.append('%s: %s[] not found' % (TBL_SRC, var))
        return re.findall(r'"(\w+)"|(OptKind::\w+|OPT_\w+)', m.group(1)) if m else []

    for names, kinds, status in (('F2_OPTION_NAMES', 'DOCUMENTED_KINDS', 'active'), ('F2_HIDDEN_OPTION_NAMES', 'HIDDEN_KINDS', 'deprecated')):
        names, kinds = [n for n, _ in tbl_array(names)], [k for _, k in tbl_array(kinds)]
        if len(names) != len(kinds):
            errors.append('%s: %d option names but %d kinds' % (TBL_SRC, len(names), len(kinds)))
        for name, kind in zip(names, kinds):
            kind_s = TBL_KINDS[kind]
            backing = guc_by_name.get('sift.table_' + name) or (guc_by_name.get('sift.async_maintenance') if name == 'auto_defrag' else None)
            dflt = backing['default'] if backing else ('' if kind_s == 'string' else (True if kind_s == 'bool' else 0))
            if kind in ('OPT_L0', 'OPT_SCALE', 'OptKind::L0', 'OptKind::Scale'):
                dflt = -1
            opts.append(dict(kind='tbl', am='sift_table', key='sift_table(%s)' % name, name=name, type=kind_s, default=dflt,
                             lo=backing['lo'] if backing else None, hi=backing['hi'] if backing else None, unit=backing['unit'] if backing else '',
                             ctx='table', short=backing['short'] if backing else '', long='', members=None, testing=False, where=TBL_SRC, status=status))

    for p, text in texts.items():
        for m in re.finditer(r'relopt_parse_elt\s+\w*tab\[\]\s*=\s*\{(.*?)\};', text, re.S):
            am = {
                'col/am/meta_pg.c': 'sift_col', 'host_pg/col_am_meta.c': 'sift_col', 'postgres/am/col/predicates.c': 'sift_col',
                'core/handler.c': 'sift', 'postgres/rt/hooks.c': 'sift',
                'col/f2/proj/am.c': 'sift_proj', 'postgres/buf/tier/gbuf.c': 'sift_proj',
                'col/f2/preagg/am.c': 'sift_preagg', 'postgres/buf/derived/rel.c': 'sift_preagg',
                'col/f2/scope/am.c': 'sift_scope', 'postgres/buf/scope/options.c': 'sift_scope',
            }.get(p)
            for e in re.findall(r'\{\s*"\w+"[^{}]*\}', m.group(1)):
                if e.count('offsetof(') > 1:
                    errors.append('src/%s: %s has a member after the offset: PG 19 has no isset_offset' % (p, e))
            parsed = set(re.findall(r'\{\s*"(\w+)"\s*,\s*RELOPT_TYPE', m.group(1)))
            if 'SIFT_DERIVED_RELOPTS(' in m.group(1):
                names = re.search(r'#define SIFT_DERIVED_RELOPTS(?:[^\n]*\\\n)*[^\n]*', texts['col/f2/preagg/ffi.h'], re.S)
                parsed.update(re.findall(r'\{\s*"(\w+)"\s*,\s*RELOPT_TYPE', names.group(0)))
            if 'SIFT_MAINT_RELOPTS' in m.group(1) or 'SIFT_DERIVED_RELOPTS(' in m.group(1):
                names = re.search(r'#define SIFT_MAINT_RELOPTS(?:[^\n]*\\\n)*[^\n]*', texts['core/maint/ffi.h'], re.S)
                parsed.update(re.findall(r'\{\s*"(\w+)"\s*,\s*RELOPT_TYPE', names.group(0)))
            for n in sorted(parsed ^ {o['name'] for o in opts if o['kind'] == 'rel' and o['am'] == am}) if am else ():
                errors.append('src/%s: reloption %s of %s is %s' % (p, n, am, 'parsed but not registered' if n in parsed else 'registered but not parsed'))

    for o in opts:
        if o['kind'] == 'rel' and (o['short'].startswith(DEPRECATED_PREFIX) or o['key'] in DIAGNOSTIC):
            o['status'] = 'deprecated'
    for key in sorted(DIAGNOSTIC - {o['key'] for o in opts}):
        errors.append('scripts/gen/options/sources.py: DIAGNOSTIC names %s, which src/ does not register' % key)

    seen = set()
    for o in opts:
        if o['key'] in seen:
            errors.append('%s: %s is defined twice' % (o['where'], o['key']))
        seen.add(o['key'])
    return opts, errors
