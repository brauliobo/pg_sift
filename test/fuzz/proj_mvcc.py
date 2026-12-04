#!/usr/bin/env python3
"""Differential fuzz of the projections of a sift_table (SIFT_PROJ_SORT: ORDER BY .. INCLUDE, SIFT_PROJ_AGG: GROUP BY .. MEASURES) against a heap twin, under
REPEATABLE READ while the parts the reader still sees die and the projections are dropped and built again.

  test/fuzz/proj_mvcc.py [--seeds 1-4] [--rounds 6] [--quick] [--out DIR] [--keep]

A seed fills pt (sift_table) and its twin ph (heap) with the same rows, VACUUMs pt into parts and creates a sort and an aggregate projection drawn from the seed.
The writes of a round (INSERT, DELETE and UPDATE of ranges, the same on both) run while a REPEATABLE READ reader holds its snapshot, between them VACUUM,
sift.maintain and a projection dropped and created again, so that a projection built after the reader's snapshot holds no row the reader sees and misses rows
it does not. The checks are GROUP BY with and without WHERE on the projection's keys, ORDER BY .. LIMIT over the sort key, and a LIMIT inside an aggregate,
read through the node on pt and from ph with sift off (test/fuzz/pgdiff.py).
"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import pgdiff  # noqa: E402

SORTS = ('ORDER BY k, id INCLUDE (v, g)', 'ORDER BY g, k, id INCLUDE (v)', 'ORDER BY k DESC, id DESC INCLUDE (v)')
AGGS = ('GROUP BY g MEASURES count(*), sum(v)', 'GROUP BY g MEASURES count(*), sum(v), min(v), max(v)', 'GROUP BY g, s MEASURES count(*), sum(v)')


class Proj(pgdiff.Case):
    def __init__(self, seed, quick):
        super().__init__(seed, quick)
        self.n = 2000 if quick else 8000
        self.next = self.n + 1
        self.gen, self.sort = 0, SORTS[0]

    def both(self, sql):
        return [sql.replace('@', 'pt'), sql.replace('@', 'ph')]

    def rows(self, lo, hi):
        return self.both(f"INSERT INTO @ SELECT i, i % 13, (i * 7919) % 1009, i % 100, 's' || (i % {self.r.choice([3, 50])}) FROM generate_series({lo}, {hi}) i;")

    def create(self):
        self.gen += 1
        self.sort = self.r.choice(SORTS)
        return [f"SELECT sift.create_projection('pt', 'sort_{self.gen}', '{self.sort}');",
                f"SELECT sift.create_projection('pt', 'agg_{self.gen}', '{self.r.choice(AGGS)}');"]

    def setup(self):
        return (['CREATE TABLE pt (id int, g int, k int, v int, s text) USING sift_table WITH (autovacuum_enabled = false);',
                 'CREATE TABLE ph (id int, g int, k int, v int, s text) WITH (autovacuum_enabled = false);']
                + self.rows(1, self.n) + ['VACUUM pt;'] + self.create())

    def rebuild(self):
        old = self.gen
        return [f"SELECT sift.drop_projection('pt', 'sort_{old}');", f"SELECT sift.drop_projection('pt', 'agg_{old}');"] + self.create()

    def dml(self):
        r, out = self.r, []
        for _ in range(r.randint(3, 6)):
            op, lo = r.randrange(6), r.randint(1, self.next)
            if op == 0:
                out += self.rows(self.next, self.next + r.randint(100, 900))
                self.next += 901
            elif op == 1:
                out += self.both(f'DELETE FROM @ WHERE id BETWEEN {lo} AND {lo + r.randint(50, 1500)};')
            elif op == 2:
                out += self.both(f'UPDATE @ SET v = v + {r.randint(1, 9)}, k = (k + {r.randint(1, 500)}) % 1009 WHERE g = {r.randrange(13)};')
            elif op == 3:
                out.append(r.choice(['VACUUM pt;', "SELECT count(*) >= 0 FROM sift.maintain('pt');"]))
            elif op == 4:
                out += self.rebuild()
            else:
                out += self.both(f'UPDATE @ SET g = (g + 1) % 13 WHERE id % {r.randint(5, 40)} = 0;')
        return out

    def settle(self):
        return ['VACUUM pt;'] + (self.rebuild() if self.r.random() < 0.3 else [])

    def checks(self):
        r = self.r
        g, a, n = r.randrange(13), r.randrange(1009), r.choice([1, 5, 37, 400])
        return [(q.replace('@', 'pt'), q.replace('@', 'ph')) for q in (
            'SELECT g, count(*), sum(v) FROM @ GROUP BY g',
            f'SELECT g, count(*), sum(v), min(v), max(v) FROM @ WHERE g < {g} GROUP BY g',
            'SELECT g, s, count(*), sum(v) FROM @ GROUP BY g, s',
            f'SELECT k, id, v FROM @ WHERE k > {a} ORDER BY k, id LIMIT {n}',
            f'SELECT k, id, v FROM @ ORDER BY k DESC, id DESC LIMIT {n}',
            f'SELECT g, k, id FROM @ WHERE g IN ({g}, {(g + 5) % 13}) ORDER BY g, k, id LIMIT {n}',
            f'SELECT count(*), sum(v) FROM (SELECT v FROM @ WHERE g = {g} ORDER BY k, id LIMIT {n}) x',
            'SELECT count(*), sum(v), count(DISTINCT id) FROM @',
        )]

    def probes(self):
        return [('SELECT g, count(*), sum(v) FROM pt GROUP BY g', r'Projection Parts Used: [1-9]'),
                (f"SELECT k, id, v FROM pt {self.sort.split(' INCLUDE')[0]} LIMIT 5", r'Sift Top-N')]


if __name__ == '__main__':
    pgdiff.main(Proj, 'proj_mvcc', __doc__)
