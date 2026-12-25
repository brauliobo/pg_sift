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
APPLIES = ['all', 'BM25', 'sift_col', 'sift_table', 'sift_proj', 'sift_preagg', 'sift_scope']
DIAGNOSTIC = {'sift(build_segments)'}
DEPRECATED_PREFIX = ('Format 1 only (deprecated', 'Deprecated')
TBL_KINDS = {
    'OPT_L0': 'int', 'OPT_SCALE': 'real', 'OPT_TEXT': 'string', 'OPT_BOOL': 'bool', 'OPT_PCT': 'int', 'OPT_KB': 'int', 'OPT_MB': 'int',
    'OptKind::L0': 'int', 'OptKind::Scale': 'real', 'OptKind::Text': 'string', 'OptKind::Bool': 'bool', 'OptKind::Pct': 'int', 'OptKind::Kb': 'int', 'OptKind::Mb': 'int',
}
TBL_SRC = 'rust/crates/sift-table-f2/src/options.rs'
COL_RELOPTS_SRC = 'rust/crates/sift-ffi/src/r3_tbl2_ffi/col_am_relopts.rs'
CTX = {'PGC_USERSET': 'session', 'PGC_SUSET': 'superuser', 'PGC_SIGHUP': 'reload', 'PGC_POSTMASTER': 'restart'}
ARGS = {'Bool': ['name', 'short', 'long', 'var', 'default', 'ctx', 'flags'],
        'Int': ['name', 'short', 'long', 'var', 'default', 'lo', 'hi', 'ctx', 'flags'],
        'Real': ['name', 'short', 'long', 'var', 'default', 'lo', 'hi', 'ctx', 'flags'],
        'String': ['name', 'short', 'long', 'var', 'default', 'ctx', 'flags'],
        'Enum': ['name', 'short', 'long', 'var', 'default', 'members', 'ctx', 'flags']}
RELARGS = {'int': ['kind', 'name', 'short', 'default', 'lo', 'hi', 'lock'], 'real': ['kind', 'name', 'short', 'default', 'lo', 'hi', 'lock'],
           'bool': ['kind', 'name', 'short', 'default', 'lock'], 'string': ['kind', 'name', 'short', 'default', 'check', 'lock'],
           'enum': ['kind', 'name', 'short', 'members', 'default', 'detail', 'lock']}


def string(a):
    if a == 'NULL':
        return ''
    return ''.join(re.sub(r'\\(.)', r'\1', s) for s in re.findall(r'"((?:\\.|[^"\\])*)"', a))


def collect(srcs):
    """srcs: {path: text} -> (options, errors)."""
    errors, defs, texts = [], {}, {}
    for path, raw in sorted(srcs.items()):
        texts[path] = strip_comments(raw)
        if path.endswith('.rs'):
            for m in re.finditer(r'^[ \t]*(?:pub(?:\([^)]*\))?[ \t]+)?const[ \t]+([A-Z][A-Z0-9_]*)[ \t]*:[^=]+=[ \t]*([^;]+);', texts[path], re.M):
                defs.setdefault(m.group(1), []).append((path, m.group(2).strip()))
        else:
            for m in re.finditer(r'^[ \t]*#[ \t]*define[ \t]+(\w+)[ \t]+(.*(?:\\\n.*)*)$', texts[path], re.M):
                defs.setdefault(m.group(1), []).append((path, m.group(2).replace('\\\n', ' ').strip()))

    def ev(expr, path, depth=0):
        e = expr.replace('i32::MAX', 'INT_MAX').replace('i32::MIN', 'INT_MIN')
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
        m = re.search(r'\b%s\[\]\s*=\s*\{(.*?)\s*\};' % re.escape(var), texts[path], re.S)
        return [(g[0], g[1].strip(), g[2].strip() == 'true') for g in re.findall(r'\{\s*"([^"]*)"\s*,\s*([^,}]+?)\s*(?:,\s*(\w+)\s*)?\}', m.group(1))] if m else None

    opts = []
    for path, text in texts.items():
        calls = [(m.start(), m.end() - 1, 'guc', m.group(1)) for m in re.finditer(r'\bDefineCustom(Bool|Int|Real|String|Enum)Variable\(', text)]
        calls += [(m.start(), m.end() - 1, 'guc', 'Enum') for m in re.finditer(r'\bsift_host_enum_option\(', text) if not text[:m.start()].rstrip().endswith('define')]
        calls += [(m.start(), m.end() - 1, 'rel', m.group(1)) for m in re.finditer(r'\badd_(int|real|bool|string|enum)_reloption\(', text)]
        if not calls:
            continue
        tl = testing_lines(text)
        for start, op, what, t in calls:
            line = text.count('\n', 0, start) + 1
            where = '%s:%d' % (path, line)
            a = split_args(text[op + 1:call_end(text, op)])
            if what == 'guc' and not a[0].startswith('"'):
                continue
            if what == 'rel' and (len(a) < 2 or not a[1].startswith('"')):
                continue
            try:
                if what == 'guc' and text.startswith('sift_host_enum_option', start):
                    a = dict(zip(['name', 'short', 'long', 'var', 'default', 'members'], a))
                    a['ctx'], a['flags'] = 'PGC_USERSET', ''
                elif what == 'guc':
                    a = dict(zip(ARGS[t], a))
                else:
                    a = dict(zip(RELARGS[t], a))
                o = dict(kind=what, type=t.lower(), where=where, testing=line in tl or string(a['name']).startswith('sift.test_'),
                         name=string(a['name']), short=norm(string(a['short'])), long=norm(string(a.get('long', 'NULL'))),
                         unit='', ctx=CTX.get(a.get('ctx', ''), ''), lo=None, hi=None, am=None, members=None, status='active')
                if what == 'rel':
                    if a['kind'] not in KIND_AM:
                        errors.append('%s: add_%s_reloption(%s, ...): unknown reloption kind' % (where, t, a['kind']))
                        continue
                    ams = KIND_AM[a['kind']]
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
                    o['default'] = next((l for l, c, _ in labels if c == a['default']), None)
                    if o['default'] is None:
                        errors.append('%s: default %s of %s not in enum labels' % (where, a['default'], o['name']))
                elif o['type'] == 'string':
                    o['default'] = string(a['default'])
                elif o['type'] == 'bool':
                    o['default'] = bool(ev(a['default'], path))
                else:
                    o['default'] = ev(a['default'], path)
                    o['lo'], o['hi'] = ev(a['lo'], path), ev(a['hi'], path)
                if what == 'rel':
                    for am in ams if isinstance(ams, tuple) else (ams,):
                        opts.append(dict(o, am=am, key='%s(%s)' % (am, o['name'])))
                else:
                    opts.append(o)
            except (ValueError, KeyError, TypeError, SyntaxError, NameError) as ex:
                errors.append('%s: %s' % (where, ex))

    # Rust-defined sift_col reloptions (COL_RELOPTS in col_am_relopts.rs, enum labels in col/am/meta_pg.c)
    col_rs = texts.get(COL_RELOPTS_SRC, '')
    if col_rs:
        col_enum_map = {}
        meta_c = texts.get('col/am/meta_pg.c', '')
        for m in re.finditer(r'case\s+(\d+)\s*:\s*add_enum_reloption\(([^;]+)\);', meta_c):
            ea = split_args(m.group(2))
            if len(ea) >= 5:
                col_enum_map[int(m.group(1))] = (ea[3].strip(), ea[4].strip())
        arr_m = re.search(r'COL_RELOPTS\s*:[^=]+=\s*&\[(.*?)\n\];', col_rs, re.S)
        if arr_m:
            body, base_off = arr_m.group(1), arr_m.start(1)
            for m in re.finditer(r'\br_(int|real|bool|str|enum)\s*\(', body):
                kind_r = m.group(1)
                op = base_off + m.end() - 1
                line = col_rs.count('\n', 0, base_off + m.start()) + 1
                where = '%s:%d' % (COL_RELOPTS_SRC, line)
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
                            errors.append('%s: enum case %d not found in col/am/meta_pg.c' % (where, ecase))
                            continue
                        evar, edef = col_enum_map[ecase]
                        labels = enum_labels(evar, 'col/am/meta_pg.c')
                        if labels is None:
                            errors.append('%s: enum labels %s not found' % (where, evar))
                            continue
                        o['members'] = [l for l, _, hidden in labels if not hidden]
                        o['default'] = next((l for l, c, _ in labels if c == edef), None)
                    elif kind_r == 'str':
                        o['default'] = string(a[2])
                    elif kind_r == 'bool':
                        o['default'] = bool(ev(a[2], COL_RELOPTS_SRC))
                    else:
                        o['default'] = ev(a[2], COL_RELOPTS_SRC)
                        o['lo'], o['hi'] = ev(a[3], COL_RELOPTS_SRC), ev(a[4], COL_RELOPTS_SRC)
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
            am = {'col/am/meta_pg.c': 'sift_col', 'core/handler.c': 'sift', 'col/f2/proj/am.c': 'sift_proj', 'col/f2/preagg/am.c': 'sift_preagg', 'col/f2/scope/am.c': 'sift_scope'}.get(p)
            for e in re.findall(r'\{\s*"\w+"[^{}]*\}', m.group(1)):
                if e.count('offsetof(') > 1:
                    errors.append('src/%s: %s has a member after the offset: PG 19 has no isset_offset' % (p, e))
            parsed = set(re.findall(r'\{\s*"(\w+)"\s*,\s*RELOPT_TYPE', m.group(1)))
            if 'SIFT_DERIVED_RELOPTS(' in m.group(1):
                names = re.search(r'#define SIFT_DERIVED_RELOPTS.*?\n\n', texts['col/f2/derived/derived.h'], re.S)
                parsed.update(re.findall(r'\{\s*"(\w+)"\s*,\s*RELOPT_TYPE', names.group(0)))
            if 'SIFT_MAINT_RELOPTS' in m.group(1) or 'SIFT_DERIVED_RELOPTS(' in m.group(1):
                names = re.search(r'#define SIFT_MAINT_RELOPTS.*?\n\n', texts['core/maint/options.h'], re.S)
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
