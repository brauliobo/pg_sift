#!/usr/bin/env python3
"""Differential fuzz of the buckets option of a sift_col index of format major 2 (the five-bin element cubes, docs/COL.md) against the heap.

  test/fuzz/buckets.py [--seeds 1-4] [--rounds 6] [--quick] [--out DIR] [--keep]

A seed builds bk(id, k, g, metrics jsonb, items jsonb) with a sift_col index over a key_cut key (the build cuts it in several key ranges and fuses the cubes of
each), buckets on a map and on an array of objects whose cuts come from the seed (values on the cuts, between them, JSON nulls, empty documents). Rounds
move the cuts (ALTER INDEX .. SET (buckets = ..), with and without REINDEX), REINDEX, delete and insert ranges, update values across the cuts, VACUUM and
sift.maintain, with a REPEATABLE READ reader holding the old rows. The checks are counts with FILTERs on, around and between the cuts, count(value),
IS NULL and per-key groups, read with the node (sift.agg_force) and from the heap with sift off (test/fuzz/pgdiff.py).
"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import pgdiff  # noqa: E402

KEYS = ('a', 'b', 'c')


class Buckets(pgdiff.Case):
    def __init__(self, seed, quick):
        super().__init__(seed, quick)
        self.n = 1500 if quick else 6000
        self.next = self.n + 1
        self.cuts = self.pick_cuts()

    def pick_cuts(self):
        c0 = self.r.choice([0, 1, 2.5, 3, 4])
        return c0, c0 + self.r.choice([1, 2, 3.5, 5])

    def opt(self):
        (a, b), (c, d) = self.cuts, self.pick_cuts()
        return f"metrics.*: [{a}, {b}]; items[].w: [{c}, {d}]"

    def doc(self, i):
        return (f"CASE ({i} * 7 + {self.r.randrange(5)}) % 11 WHEN 0 THEN NULL WHEN 1 THEN '{{}}' "
                f"WHEN 2 THEN jsonb_build_object('a', NULL, 'b', {self.cuts[0]}) "
                f"ELSE jsonb_build_object('a', (({i} * 13) % 9) * 0.5, 'b', (({i} * 7) % 11) - 2.0, 'c', {self.cuts[1]} + ({i} % 3) - 1) END")

    def rows(self, lo, hi):
        return (f"INSERT INTO bk SELECT i, i % {self.r.choice([7, 37, 101])}, i % 5, {self.doc('i')}, "
                f"jsonb_build_array(jsonb_build_object('w', (i % 9)::float8), jsonb_build_object('w', {self.cuts[0]})) FROM generate_series({lo}, {hi}) i;")

    def setup(self):
        return ['CREATE TABLE bk (id int PRIMARY KEY, k int, g int, metrics jsonb, items jsonb) WITH (autovacuum_enabled = false);',
                self.rows(1, self.n),
                f"CREATE INDEX bk_col ON bk USING sift_col (id, k, g, metrics, items) WITH (key_cut = k, paths = 'metrics.* float8, items[]{{w float8}}', "
                f"buckets = '{self.opt()}');",
                'VACUUM ANALYZE bk;']

    def ddl(self):
        r, out = self.r, []
        if r.random() < 0.6:
            self.cuts = self.pick_cuts()
            out.append(f"ALTER INDEX bk_col SET (buckets = '{self.opt()}');")
        if r.random() < 0.5:
            out.append(r.choice(['REINDEX INDEX bk_col;', 'REINDEX INDEX CONCURRENTLY bk_col;']))
        return out

    def dml(self):
        r, out = self.r, []
        for _ in range(r.randint(2, 5)):
            op = r.randrange(5)
            lo = r.randint(1, self.next)
            if op == 0:
                out.append(self.rows(self.next, self.next + r.randint(50, 600)))
                self.next += 601
            elif op == 1:
                out.append(f'DELETE FROM bk WHERE id BETWEEN {lo} AND {lo + r.randint(10, 400)};')
            elif op == 2:
                out.append(f"UPDATE bk SET metrics = jsonb_set(coalesce(metrics, '{{}}'), '{{{r.choice(KEYS)}}}', to_jsonb({r.choice(self.cuts)} + {r.choice([-1, 0, 0.5, 1])}::float8)) "
                           f'WHERE id % {r.randint(3, 17)} = {r.randrange(3)};')
            elif op == 3:
                out.append(r.choice(['VACUUM bk;', "SELECT count(*) >= 0 FROM sift.maintain('bk_col');", 'VACUUM (FREEZE) bk;']))
            else:
                out.append(f"UPDATE bk SET g = g + 1, items = '[]' WHERE k = {r.randrange(7)};")
        return out

    def checks(self):
        c0, c1 = self.cuts
        v = 'm.value::float8'
        return [(q, q) for q in (
            f'SELECT m.key, count(*), count(*) FILTER (WHERE {v} >= {c1}), count(*) FILTER (WHERE {v} > {c0} AND {v} < {c1}), count(*) FILTER (WHERE {v} <= {c0}) '
            'FROM bk, jsonb_each_text(bk.metrics) m GROUP BY 1',
            f'SELECT m.key, count(*) FILTER (WHERE {v} = {c0}), count(*) FILTER (WHERE {v} < {c0}), count(*) FILTER (WHERE m.value IS NULL) '
            'FROM bk, jsonb_each_text(bk.metrics) m GROUP BY 1',
            f"SELECT g, count(*) FILTER (WHERE (metrics->>'a')::float8 >= {c1}), count((metrics->>'b')::float8), count(*) FILTER (WHERE metrics IS NULL) FROM bk GROUP BY g",
            f"SELECT k % 7, count(*), count(*) FILTER (WHERE (metrics->>'c')::float8 > {c0}) FROM bk GROUP BY 1",
            f"SELECT count(*), count(*) FILTER (WHERE (e->>'w')::float8 >= {c1}) FROM bk, jsonb_array_elements(bk.items) e",
        )]

    def settle(self):
        return ['VACUUM bk;']

    def probes(self):
        return [(f"SELECT m.key, count(*) FILTER (WHERE m.value::float8 >= {self.cuts[1]}) FROM bk, jsonb_each_text(bk.metrics) m GROUP BY 1", r'[1-9]\d* answered from stored aggregates')]


if __name__ == '__main__':
    pgdiff.main(Buckets, 'buckets', __doc__)
