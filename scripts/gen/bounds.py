"""Compile module-local phase declarations into a fixed registry and checked integer expressions."""
import ast
import hashlib
import json
import re
from pathlib import Path

from lib import read, strip_comments

VERSION = 1
UNKNOWN = 'sift_bound_unknown()'
UNITS = ('bytes', 'granules', 'tokens', 'rows', 'segments', 'count', 'pages', 'comparisons', 'keys', 'windows')
KINDS = ('hard', 'model', 'observed', 'unbounded')
REDUCTIONS = ('sum', 'gauge', 'peak')
ROLES = ('admission', 'work', 'io', 'visit')
MAX = (1 << 64) - 1
OPS = dict(add=lambda a, b: a + b, sub=lambda a, b: a - b, mul=lambda a, b: a * b, min=min, max=max,
           floor_div=lambda a, b: a // b, ceil_div=lambda a, b: -(-a // b),
           align=lambda a, b: -(-a // b) * b, ceil_log=lambda a, b: ceil_log(a, b),
           if_positive=lambda a, b: b if a else 0)


def ceil_log(n, base):
    depth = 0
    while n > 1:
        n = -(-n // base)
        depth += 1
    return depth


def require(condition, message):
    if not condition:
        raise ValueError(message)


def symbol(name):
    require(re.fullmatch(r'[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)*', name), 'invalid identifier ' + name)
    return name.replace('.', '_')


def expression(node, dims, limits, used):
    if isinstance(node, ast.Constant) and type(node.value) is int:
        require(0 <= node.value <= MAX, 'integer overflow')
        return 'count', node.value, 'sift_bound_value(UINT64_C(%d))' % node.value, node.value
    if isinstance(node, ast.Name):
        require(node.id in dims, 'unknown or late dimension ' + node.id)
        return dims[node.id], None, 'in->' + node.id, node.id
    require(isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and not node.keywords, 'invalid expression')
    op = node.func.id
    if op in ('L', 'zero'):
        require(len(node.args) == 1 and isinstance(node.args[0], ast.Name), 'expected a typed leaf')
        key = node.args[0].id
        if op == 'zero':
            require(key in UNITS, 'invalid unit ' + key)
            return key, 0, 'sift_bound_value(0)', [op, key]
        require(key in limits and limits[key]['hooked'], 'unknown or inactive limit ' + key)
        used.add(key)
        return limits[key]['unit'], None, 'in->lim_' + key, [op, key]
    require(op in OPS and len(node.args) == 2, 'invalid operator ' + op)
    (u, a, left, x), (v, b, right, y) = [expression(n, dims, limits, used) for n in node.args]
    if op == 'mul':
        require('count' in (u, v), 'multiply by a scalar')
        unit = v if u == 'count' else u
    elif op in ('ceil_div', 'floor_div', 'ceil_log'):
        require(v == 'count' and (b is None or b >= (2 if op == 'ceil_log' else 1)), 'invalid divisor')
        unit = 'count' if op == 'ceil_log' else u
    else:
        require(u == v, 'incompatible units ' + u + ' and ' + v)
        require(op != 'align' or b != 0, 'invalid alignment')
        unit = u
    value = None if a is None or b is None else OPS[op](a, b)
    require(value is None or 0 <= value <= MAX, 'integer overflow')
    return unit, value, 'sift_bound_%s(%s, %s)' % (op, left, right), [op, x, y]


def compile_phase(p, limits, sources, fixture, allow_ported=False):
    phase = p['operation'] + '.' + p['phase']
    require(p['phase'] in p['lifecycle'].split() and type(p['windows']) is int and
            0 < p['windows'] <= MAX, 'invalid phase or windows')
    require(all(p[field] for field in ('source', 'feature', 'variant', 'participants', 'owners', 'pass',
                                       'path', 'oracle', 'axis')), 'missing owner or test evidence')
    require(p['budget'] in ('MAINT', 'WORK', 'HASH'), 'invalid budget')
    require(re.fullmatch(r'[a-z_0-9]+/[a-z_0-9]+', p['case']) and fixture, 'unreachable test ' + p['case'])
    require(set(p['sites']) <= {r[0] for r in p['resources']}, 'unknown charging site')
    for owner in [p['entry'], *p['owners'], p['site'], *p['sites'].values()]:
        path, name = owner.split('@')
        if not allow_ported:
            require(re.search(r'^' + re.escape(name) + r'\s*\([^;{}]*\)\s*\{', sources.get(path, ''), re.M),
                    'stale owner ' + owner + ': bind the defining function')
    dims = {**p['inputs'], **p['measured']}
    require(len(dims) == len(p['inputs']) + len(p['measured']), 'ambiguous dimension')
    require(set(dims.values()) <= set(UNITS), 'invalid dimension unit')
    resources = {}
    for name, unit, kind, reduction, role, expr, action in p['resources']:
        key = symbol(phase + '.' + name)
        require(key not in resources, 'duplicate resource ' + name)
        require(unit in UNITS, 'invalid unit ' + unit)
        require(kind in KINDS and action and reduction in REDUCTIONS, 'invalid kind or reduction')
        require(role in ROLES and (kind == 'hard') == (role == 'admission'),
                'only admission may be hard')
        require((expr is None) == (kind in ('observed', 'unbounded')), 'observation must have no bound')
        require(symbol(name) not in dims, 'self prediction ' + name)
        used, code, tree = set(), UNKNOWN, None
        if expr is not None:
            inputs = p['inputs'] if kind == 'hard' else dims
            actual, _, code, tree = expression(ast.parse(expr, mode='eval').body, inputs, limits, used)
            require(unit == actual, 'unit mismatch for ' + name)
        resources[key] = dict(id=name, unit=unit, kind=kind, reduction=reduction, role=role, expression=expr,
                              action=action, site=p['sites'].get(name, p['site']), limits=sorted(used), tree=tree, code=code)
    roles = {r['role'] for r in resources.values()}
    require({'work', 'io'} <= roles or roles == {'visit'}, 'missing phase rule')
    for r in resources.values():
        if r['role'] == 'visit':
            require((r['kind'], r['unit'], r['reduction']) == ('observed', 'count', 'sum'), 'invalid visit')
    require(any(r['role'] == 'admission' for r in resources.values()) or
            all(r['kind'] == 'observed' for r in resources.values()), 'missing admission rule')
    return dict(p, id=phase, resources=resources)


def bindings(phases, sources):
    test = read('test/sql/core/limits_registry.sql')
    require(re.search(r'(?m)^SELECT phase_id, resource_id, unit, kind, test_id, bound FROM sift\._test_phases\(', test),
            'limits_registry.sql: restore the declaration identity query')
    expected = set()
    for line in read('test/expected/core/limits_registry.out').splitlines():
        fields = tuple(f.strip() for f in line.split('|'))
        if len(fields) == 6 and '.' in fields[0]:
            expected.add(fields[:5])
    keys = set()
    for key, p in phases.items():
        for r in p['resources'].values():
            row = (p['id'], r['id'], r['unit'], r['kind'], p['case'])
            require(row in expected, 'missing SQL test binding for %s: verify ID, unit, kind and fixture' % (row,))
            expected.remove(row)
            keys.add((key, symbol(r['id']), r['unit']))
    require(not expected, 'stale SQL test bindings: %s' % sorted(expected))
    for path, source in sources.items():
        if path in ('core/bounds.h', 'core/cachebudget.h') or 'sift_resource_id' not in source:
            continue
        for match in re.finditer(r'\bsift_resource_id\s*\(([^)]*)\)', source):
            call = tuple(s.strip() for s in match[1].split(','))
            require(call in keys, '%s: bind %s to one declared phase, resource and unit' % (path, match[0]))


def register(phases, phase):
    key = symbol(phase['id'])
    require(key not in phases, 'duplicate phase ' + key)
    phases[key] = phase


def registry(limits, sources):
    phases = {}
    allow_ported = Path('rust').is_dir()
    for path in sorted(Path('src').rglob('*.bounds.def')):
        p = json.loads(read(path))
        test = Path(p['fixture'])
        try:
            phase = compile_phase(p, limits, sources, test.is_file() and
                                  re.fullmatch(r'test/(sql/.+\.sql|t/.+\.sh)', str(test)) and test.stat().st_size,
                                  allow_ported=allow_ported)
            register(phases, phase)
        except (ValueError, SyntaxError, KeyError) as e:
            raise ValueError('%s: %s' % (path, e)) from e
    require(phases, 'missing phase declarations')
    bindings(phases, sources)
    return phases


def inventory(phases, sources):
    modules = {}

    def module(path):
        parts = path.split('/')
        name = '/'.join(parts[:2 if parts[1] in ('f1', 'f2') else 1])
        return modules.setdefault(name, {'declared': [], 'observed-only': [], 'unclassified': []})

    classified = set()
    for p in phases.values():
        for owner in [p['entry'], *p['owners']]:
            classified.add(owner.split('@')[0])
        for r in p['resources'].values():
            path = r['site'].split('@')[0]
            classified.add(path)
            status = 'observed-only' if r['kind'] == 'observed' else 'declared'
            module(path)[status].append(dict(site=r['site'], phase=p['id'], resource=r['id'], unit=r['unit']))
    for path in sorted(sources.keys() - classified):
        if path.endswith('.c') and not path.endswith(('_test.c', '/test.c')):
            module(path)['unclassified'].append(path)
    return modules


def macro(name, rows):
    return ['#define ' + name + '(X) ' + chr(92)] + [
        '\tX(' + ', '.join(row) + ')' + (' ' + chr(92) if i < len(rows) - 1 else '')
        for i, row in enumerate(rows)] + ['']


def render(phases, limits):
    ops, resources, exprs, dims, used = [], [], {}, {}, set()
    doc = dict(schema_version=VERSION, units=UNITS, kinds=KINDS, roles=ROLES, reductions=REDUCTIONS, phases=[])
    for key, p in phases.items():
        args = list(p['inputs']) + list(p['measured'])
        for name in args:
            require(symbol(name) == name and not name.startswith('lim_'), 'invalid input ' + name)
            unit = {**p['inputs'], **p['measured']}[name]
            require(dims.setdefault(name, unit) == unit, 'conflicting units for ' + name)
        ops.append([key, json.dumps(p['id']), 'SIFT_BUDGET_' + p['budget'] + '_MEM', str(p['windows'])] +
                   [json.dumps(p[f]) for f in ('operation', 'phase', 'source', 'case', 'fixture', 'entry', 'site')] +
                   [json.dumps(','.join(args)), json.dumps(p['variant']), json.dumps(p['participants']),
                    json.dumps(p['lifecycle']), json.dumps(p['pass']), json.dumps(','.join(p['owners']))])
        rows = []
        for rid, r in p['resources'].items():
            used.update(r['limits'])
            resources.append([rid, key, r['unit'], r['kind'], r['reduction'], r['role'], json.dumps(r['id']),
                              json.dumps(r['expression']) if r['expression'] else 'NULL', json.dumps(r['action']),
                              json.dumps(r['site']), json.dumps(','.join(r['limits']))])
            exprs.setdefault(r['code'], []).append('\t\tcase SIFT_RESOURCE_' + rid + ':')
            rows.append({k: v for k, v in r.items() if k != 'code'})
        doc['phases'].append(dict(p, resources=rows, arguments=args))
    doc['limits'] = {k: [limits[k]['macro'], limits[k]['unit'], limits[k]['v']] for k in sorted(used)}
    digest = hashlib.sha256(json.dumps(doc, sort_keys=True).encode()).hexdigest()
    doc['schema_digest'] = digest
    header = ['/* Generated by scripts/gen/limits.sh */', '#ifndef SIFT_BOUNDS_GEN_H', '#define SIFT_BOUNDS_GEN_H', '',
              '#define SIFT_BOUNDS_VERSION %d' % VERSION, '#define SIFT_BOUNDS_DIGEST "%s"' % digest, '']
    header += macro('SIFT_OPERATIONS', ops) + ['#include "core/bounds/resources.h"', '']
    by_area = {}
    for row in resources:
        by_area.setdefault(row[1].split('_', 1)[0], []).append(row)
    outputs = {}
    resource_header = [header[0], '#ifndef SIFT_BOUNDS_RESOURCES_H', '#define SIFT_BOUNDS_RESOURCES_H', '']
    for area_name in sorted(by_area):
        inc = 'core/bounds/resources/%s.h' % area_name
        guard = 'SIFT_BOUNDS_RESOURCES_%s_H' % area_name.upper()
        mac = 'SIFT_RESOURCES_%s' % area_name.upper()
        part = [header[0], '#ifndef ' + guard, '#define ' + guard, '']
        part += macro(mac, by_area[area_name]) + ['#endif', '']
        outputs['src/' + inc] = '\n'.join(part)
        resource_header.append('#include "%s"' % inc)
    resource_header += ['', '#define SIFT_RESOURCES(X) \\']
    area_macs = ['\tSIFT_RESOURCES_%s(X)' % a.upper() for a in sorted(by_area)]
    resource_header += [m + ' \\' for m in area_macs[:-1]] + [area_macs[-1], '', '#endif', '']
    for name, prefix, items in [('Unit', 'UNIT', UNITS), ('Kind', 'BOUND', KINDS),
                                ('Reduction', 'REDUCE', REDUCTIONS), ('Role', 'ROLE', ROLES)]:
        header += ['typedef enum SiftBound' + name, '{']
        header += ['\tSIFT_%s_%s,' % (prefix, item) for item in items]
        header += ['} SiftBound%s;' % name, '']
    header += macro('SIFT_BOUND_INPUTS', [[k] for k in sorted(dims)])
    header += macro('SIFT_BOUND_LIMITS', [[k] for k in sorted(used)])
    header += ['#endif', '']
    body = ['/* Generated by scripts/gen/limits.sh */', 'SiftPhaseInputs', 'sift_phase_inputs(void)', '{',
            '\treturn (SiftPhaseInputs) {']
    for k in sorted(used):
        body.append('\t\t.lim_%s = sift_bound_value(sift_limit(%s, %s)),' % (k, k, limits[k]['macro']))
    cases = [line for code, labels in exprs.items() if code != UNKNOWN for line in [*labels, '\t\t\treturn ' + code + ';']]
    body += ['\t};', '}', '', 'SiftBoundValue', 'sift_resource_bound(SiftResourceId id, const SiftPhaseInputs *in)',
             '{', '\tswitch (id)', '\t{', *cases, '\t\tdefault:', '\t\t\tbreak;', '\t}',
             '\treturn ' + UNKNOWN + ';', '}', '']
    outputs.update({'src/core/bounds/resources.h': '\n'.join(resource_header),
                    'src/core/bounds/gen.h': '\n'.join(header), 'src/core/bounds_eval.h': '\n'.join(body)})
    return doc, outputs


def markdown(doc):
    lines = ['## Resource declarations', '',
             'Schema %d, `%s`.' % (doc['schema_version'], doc['schema_digest']), '',
             'These rules describe the contract for each phase. Registration alone does not prove enforcement or measurement.',
             'The EXPLAIN identity fields are `Schema Version`, `Schema Digest`, `Operation ID`, `Phase ID`, `Resource ID`, `Unit` and `Kind`.',
             'Hard rules apply before admission. Models compare independent inputs after execution. Observations have no cap.',
             'Zero input counts as zero. A missing input, overflow, negative difference or invalid divisor yields no finite bound.',
             'Run `scripts/gen/limits.sh --inventory` for expression trees, fixture bindings and all source paths by module.', '',
             '| Phase | Resource | Unit | Kind | Rule | Action | Owner | Test |', '|---|---|---|---|---|---|---|---|']
    for p in doc['phases']:
        for r in p['resources']:
            fields = (p['id'], r['id'], r['unit'], r['kind'], r['expression'] or '—', r['action'], r['site'], p['case'])
            lines.append('| ' + ' | '.join('`%s`' % v for v in fields) + ' |')
    return '\n'.join(lines) + '\n'


def selftest():
    from copy import deepcopy
    path = 'src/bm25/merge/select.bounds.def'
    base = json.loads(read(path))
    limits = {'bm25_merge_inputs': dict(unit='segments', hooked=True)}
    sources = {}
    for s in [base['entry'], *base['owners'], base['site'], *base['sites'].values()]:
        f, fn = s.split('@')
        if Path('src/' + f).is_file():
            sources[f] = strip_comments(read('src/' + f))
        else:
            sources[f] = sources.get(f, '') + fn + '(void)\n{\n}\n'
    phase = compile_phase(base, limits, sources, True)
    phases = {}
    register(phases, phase)
    try:
        register(phases, phase)
    except ValueError as e:
        assert 'duplicate phase' in str(e), e
    else:
        raise AssertionError('accepted duplicate phase')
    for reason, edit in [
        ('duplicate resource', lambda p: p['resources'].append(p['resources'][0])),
        ('invalid unit', lambda p: p['resources'][0].__setitem__(1, 'octets')),
        ('only admission', lambda p: p['resources'][0].__setitem__(2, 'hard')),
        ('stale owner', lambda p: p.update(site='missing.c@pick')),
        ('integer overflow', lambda p: p['resources'][1].__setitem__(5, 'mul(add(18446744073709551615, 1), fanin)')),
        ('invalid divisor', lambda p: p['resources'][1].__setitem__(5, 'floor_div(fanin, 0)')),
        ('unknown or inactive', lambda p: p['resources'][1].__setitem__(5, 'L(unknown)')),
        ('late dimension', lambda p: p['resources'][1].__setitem__(5, 'mul(generations, fanin)')),
        ('unit mismatch', lambda p: p['resources'][1].__setitem__(5, 'zero(bytes)')),
        ('unreachable test', lambda p: p.update(case='')),
    ]:
        p = deepcopy(base)
        edit(p)
        try:
            compile_phase(p, limits, sources, True)
        except ValueError as e:
            assert reason in str(e), e
        else:
            raise AssertionError('accepted ' + reason)
