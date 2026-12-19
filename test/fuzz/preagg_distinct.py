#!/usr/bin/env python3
"""Differential fuzz of the exact distinct sets of a sift_preagg index under deletes and updates, against the heap.

  test/fuzz/preagg_distinct.py [--seeds 1-4] [--rounds 6] [--quick] [--out DIR] [--keep]

A seed builds pd(id, entity, pair, category, doc jsonb) with a summary by entity over the keys of doc: count(distinct id) (one row a value), count(distinct pair) (two
rows a value), count(distinct category) (many rows a value) and buckets on the values, mostly by part (where deletes fold into the stored sets) and some by granule.
Both rows of a pair carry the same keys and values, so a set holds members more than once and a delete that takes too much or too little of a member answers wrong. The
members of an entity come from the seed, from one to past the packed sets of 8,192 values. Rounds delete single rows, every row of some values and ranges, update values
across the cuts and to NULL, insert rows, VACUUM and refresh the summary (sift.maintain), with a REPEATABLE READ reader holding the old rows. The checks are
count(distinct) by entity and key, with FILTERs on the buckets, and over all entities, read with the node (sift.agg_force) and from the heap with sift off
(test/fuzz/pgdiff.py).
"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import pgdiff  # noqa: E402


class PreaggDistinct(pgdiff.Case):
    def __init__(self, seed, quick):
        super().__init__(seed, quick)
        self.n = 3000 if quick else 12000
        self.next = self.n + 1
        self.size = self.r.choice([1, 3, 63, 64, 65, 200, 1000, 9000])
        self.cuts = self.r.choice([(0, 3), (2, 6), (5, 8)])

    def value(self, i):
        return f"CASE WHEN ({i} * 31) % 17 = 0 THEN NULL ELSE (({i} * 7) % 11) - 2 END"

    def rows(self, lo, hi):
        return (f"INSERT INTO pd SELECT i, i / {self.size}, i / 2, i % {self.r.choice([3, 5, 7])}, "
                f"CASE WHEN i % 23 = 0 THEN jsonb_build_object('a', {self.value('(i / 2)')}) "
                f"ELSE jsonb_build_object('a', {self.value('(i / 2)')}, 'b', {self.value('(i / 2 + 3)')}) END FROM generate_series({lo}, {hi}) i;")

    def setup(self):
        c0, c1 = self.cuts
        grain = self.r.choice(['part', 'part', 'part', 'granule'])
        return ['CREATE TABLE pd (id int PRIMARY KEY, entity int, pair int, category int, doc jsonb) WITH (autovacuum_enabled = false);',
                self.rows(1, self.n),
                'VACUUM (FREEZE, ANALYZE) pd;',
                "CREATE INDEX pd_col ON pd USING sift_col (id, entity, pair, category, doc) WITH (key_order = 'id', paths = 'doc.* float8', preagg = 'off');",
                f"CREATE INDEX pd_pa ON pd USING sift_preagg (entity) WITH (unnest = 'doc.*', "
                f"measures = 'avg(value), count(distinct id), count(distinct pair), count(distinct category), buckets(value, {c0}, {c1})', granularity = '{grain}', refresh = 'manual');"]

    def dml(self):
        r, out = self.r, []
        for _ in range(r.randint(2, 6)):
            op = r.randrange(6)
            lo = r.randint(1, self.next)
            if op == 0:
                out.append(f'DELETE FROM pd WHERE id IN ({", ".join(str(r.randint(1, self.next)) for _ in range(r.randint(1, 6)))});')
                out.append(f'DELETE FROM pd WHERE pair IN ({", ".join(str(r.randint(1, self.next // 2)) for _ in range(r.randint(1, 12)))});')
            elif op == 1:
                out.append(f'DELETE FROM pd WHERE id BETWEEN {lo} AND {lo + r.randint(0, 40)};')
            elif op == 2:
                out.append(f"UPDATE pd SET doc = jsonb_set(doc, '{{a}}', to_jsonb({r.choice(self.cuts)} + {r.choice([-1, 0, 1])})) WHERE id BETWEEN {lo} AND {lo + r.randint(0, 5)};")
            elif op == 3:
                out.append(f"UPDATE pd SET doc = jsonb_set(doc, '{{b}}', 'null') WHERE id = {lo};")
            elif op == 4:
                out.append(self.rows(self.next, self.next + r.randint(1, 200)))
                self.next += 201
            elif r.random() < 0.3:
                out.append("SELECT count(*) >= 0 FROM sift.maintain('pd_pa');")
        return out

    def settle(self):
        return ['VACUUM pd;', "SELECT count(*) >= 0 FROM sift.maintain('pd_pa');"]

    def checks(self):
        c0, c1 = self.cuts
        v = 'm.value::float8'
        return [(q, q) for q in (
            f'SELECT entity, m.key, count(DISTINCT id), count(DISTINCT id) FILTER (WHERE {v} < {c0}), count(DISTINCT pair), '
            f'count(DISTINCT pair) FILTER (WHERE {v} = {c1}), count(DISTINCT category) FROM pd, jsonb_each_text(pd.doc) m GROUP BY 1, 2',
            f'SELECT m.key, count(DISTINCT id), count(DISTINCT pair) FILTER (WHERE {v} > {c0}), count(DISTINCT category) FROM pd, jsonb_each_text(pd.doc) m GROUP BY 1',
            'SELECT entity, count(DISTINCT pair), count(DISTINCT category) FROM pd, jsonb_each_text(pd.doc) m GROUP BY 1',
        )]

    def probes(self):
        return [('SELECT entity, m.key, count(DISTINCT pair) FROM pd, jsonb_each_text(pd.doc) m GROUP BY 1, 2', r'[1-9]\d* answered from stored aggregates')]


if __name__ == '__main__':
    pgdiff.main(PreaggDistinct, 'preagg_distinct', __doc__)
