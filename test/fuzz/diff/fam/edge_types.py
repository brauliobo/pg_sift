# The family of the edge values of the types (table edg): a nondeterministic ICU collation, domains over text and int[], float4 casts of float8 JSON
# leaves, JSON keys with whitespace, BC timestamps under date_trunc, the sign of a float8 zero sum, NaN and the infinities in sums, minima and maxima.

from .basic import where

JSON_KEYS = ['a b', ' k', 'x\ty', 'v']
# the group keys: a nondeterministic key is printed through upper(), the same for every member of a group whichever member a plan keeps
EDGE_KEYS = [('e.ci', 'upper(e.ci)'), ('e.dt', 'e.dt'), ('e.g', 'e.g'), ("date_trunc('month', e.ts)", "date_trunc('month', e.ts)"),
             ("date_trunc('year', e.ts)", "date_trunc('year', e.ts)"), ("e.doc->>'a b'", "e.doc->>'a b'"), ("e.doc->>' k'", "e.doc->>' k'"),
             ("(e.doc->>'v')::float4", "(e.doc->>'v')::float4"), ('cardinality(e.da)', 'cardinality(e.da)'), ('e.da', 'e.da')]
EDGE_AGGS = ['count(*)', 'count(e.ci)', 'count(DISTINCT e.ci)', 'count(DISTINCT e.dt)', 'min(e.dt)', 'max(e.dt)', 'min(cardinality(e.da))', 'max(e.da[1])',
             "avg((e.doc->>'v')::float4)", "min((e.doc->>'v')::float4)", "max((e.doc->>'v')::float4)", "sum((e.doc->>'v')::float4::float8)",
             "sum((e.doc->>'a b')::int)", "count(e.doc->>'x\ty')", "min(e.doc->>' k')", 'min(e.ts)', 'max(e.ts)', "count(DISTINCT date_trunc('month', e.ts))",
             '(sum(e.f) FILTER (WHERE e.f = 0))::text', 'sum(e.f)', 'min(e.f)', 'max(e.f)', 'avg(e.f)',
             'sum(e.fx)', 'min(e.fx)', 'max(e.fx)', 'avg(e.fx)', 'sum(e.fx * 2)', 'sum(e.fx - e.fx)', 'max(e.fx + 1)', 'sum(e.f + e.fx)',
             "count(*) FILTER (WHERE e.fx = 'NaN')", 'sum(CASE WHEN e.fx > 0 THEN e.fx END)', "count(*) FILTER (WHERE e.fx = '-Infinity')"]
EDGE_PREDS = [lambda r: f"e.ci = '{r.choice(['abc', 'ABD', 'e', 'É', 'x y'])}'", lambda r: f"e.ci <> '{r.choice(['abc', 'E'])}'",
              lambda r: f"e.dt = 'd{r.randrange(9)}'", lambda r: f"e.dt IN ('d{r.randrange(9)}', 'd{r.randrange(9)}')", lambda r: f'e.da @> ARRAY[{r.randrange(6)}]',
              lambda r: f'cardinality(e.da) {r.choice(["=", ">", "<"])} {r.randrange(4)}', lambda r: f"e.doc ? '{r.choice(JSON_KEYS)}'",
              lambda r: f'e.doc @> \'{{"a b": {r.randrange(5)}}}\'', lambda r: f"(e.doc->>'v')::float4 {r.choice(['>', '<'])} {r.randrange(-150, 160)}",
              lambda r: f"e.ts {r.choice(['<', '>='])} timestamp '0001-01-01 BC'", lambda r: f"e.ts {r.choice(['<', '>='])} timestamp '0002-06-01 00:00:00 BC'",
              lambda r: f"date_trunc('month', e.ts) = timestamp '0001-0{r.randrange(1, 10)}-01 BC'", lambda r: f"e.f {r.choice(['=', '<=', '>='])} 0",
              lambda r: f"e.fx {r.choice(['=', '<>'])} '{r.choice(['NaN', 'Infinity', '-Infinity'])}'", lambda r: f'e.fx > {r.randrange(250)}',
              lambda r: f'e.g {r.choice(["=", "<>", "<"])} {r.randrange(7)}', lambda r: f'e.id % {r.choice([2, 3, 10])} = 0']


def gen_edge_types(r, ctx):
    ks = r.sample(EDGE_KEYS, r.choice([0, 1, 1, 2]))
    ag = list(dict.fromkeys(r.sample(EDGE_AGGS, r.randrange(1, 6))))
    where_ = [r.choice(EDGE_PREDS)(r) for _ in range(r.randrange(0, 3))]
    return dict(keys=[k for _, k in ks], groups=[g for g, _ in ks], aggs=ag, where=where_)


def render_edge_types(p):
    sel = ', '.join([f'{k} AS k{i}' for i, k in enumerate(p['keys'])] + [f'{a} AS a{i}' for i, a in enumerate(p['aggs'])])
    group = ' GROUP BY ' + ', '.join(p['groups']) if p['groups'] else ''
    return f"SELECT {sel} FROM edg e {where(p)}{group}", False
