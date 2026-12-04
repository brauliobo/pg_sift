#!/usr/bin/env python3
"""Differential fuzz of a partitioned sift_table whose partitions disagree on attnum (DROP / ADD COLUMN, partitions made and attached later) against a heap twin,
under column-delta updates, a scope on the partitions and unnest / jsonb_each reads.

  test/fuzz/tbl_part_delta.py [--seeds 1-4] [--rounds 6] [--quick] [--out DIR] [--keep]

A seed makes facts (PARTITION BY RANGE (id), every partition a sift_table with the scope tenant_id: parent_id -> key_sets(parent_id, tenant_id)) and its heap
twin facts_h, with a column dropped before the rows come, so that the first partitions carry a dropped attnum. While no one reads, a round adds a column
with a default, drops one it added, creates the next partition from the parent's live columns (LIKE: compact attnums) and attaches it, or rewrites one
(VACUUM FULL); the same DDL goes to the twin. While a REPEATABLE READ reader holds its snapshot it inserts, deletes, updates one scalar of a few rows (the
column deltas of a part), edits key_sets (the journal of the scope), VACUUMs and runs sift.maintain. The checks read SELECT * in order (the attnum map of
every partition), GROUP BY over the added columns, the scope as a semi-join on key_sets, jsonb_each_text of a map and unnest of an array, through the node
(sift.agg_force) on facts and with sift off on facts_h (test/fuzz/pgdiff.py).
"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import pgdiff  # noqa: E402

SPAN = 4000
SCOPE = 'tenant_id: parent_id -> key_sets(parent_id, tenant_id) cols(v)'


class TblPart(pgdiff.Case):
    def __init__(self, seed, quick):
        super().__init__(seed, quick)
        self.parts = 2
        self.next = 1
        self.added = []
        self.gen = 0

    def both(self, sql):
        return [sql.replace('@', 'facts'), sql.replace('@', 'facts_h')]

    def part(self, n, like):
        lo, hi = (n - 1) * SPAN, n * SPAN
        return [f'CREATE TABLE facts_{n} (LIKE facts) USING sift_table WITH (autovacuum_enabled = false);' if like else
                f'CREATE TABLE facts_{n} PARTITION OF facts FOR VALUES FROM ({lo}) TO ({hi}) USING sift_table WITH (autovacuum_enabled = false);',
                f"SELECT sift.table_set_option('facts_{n}', 'scope', '{SCOPE}');"] + (
               [f'ALTER TABLE facts ATTACH PARTITION facts_{n} FOR VALUES FROM ({lo}) TO ({hi});',
                f'CREATE TABLE facts_h_{n} PARTITION OF facts_h FOR VALUES FROM ({lo}) TO ({hi});'] if like else
               [f'CREATE TABLE facts_h_{n} PARTITION OF facts_h FOR VALUES FROM ({lo}) TO ({hi}) WITH (autovacuum_enabled = false);'])

    def rows(self, count):
        lo = self.next
        hi = min(lo + count, self.parts * SPAN) - 1
        self.next = hi + 1
        if lo > hi:
            return []
        cols = ', '.join(['id', 'parent_id', 'g', 'v', 'doc', 'tags'] + self.added)
        extra = ''.join(f', i % {7 + k}' for k in range(len(self.added)))
        return self.both(f"INSERT INTO @ ({cols}) SELECT i, 1 + (i * {self.r.choice([7, 31])}) % 50, i % 6, i % 97, "
                         f"CASE WHEN i % 11 = 0 THEN NULL ELSE jsonb_build_object('a', i % 5, 'b', (i % 9) - 4) END, "
                         f"CASE WHEN i % 7 = 0 THEN NULL ELSE ARRAY[i % 4, i % 3, 2] END{extra} FROM generate_series({lo}, {hi}) i;")

    def setup(self):
        out = ['CREATE TABLE key_sets (parent_id int, tenant_id int, PRIMARY KEY (parent_id, tenant_id)) WITH (autovacuum_enabled = false);',
               'INSERT INTO key_sets SELECT i, 1 + i % 4 FROM generate_series(1, 50) i;',
               'INSERT INTO key_sets SELECT i, 1 + (i * 3) % 4 FROM generate_series(1, 50, 3) i ON CONFLICT DO NOTHING;',
               "CREATE INDEX key_sets_col ON key_sets USING sift_col (parent_id, tenant_id) WITH (track_changes = 'ctid');"]
        for t in ('facts', 'facts_h'):
            out.append(f'CREATE TABLE {t} (id int NOT NULL, junk text, parent_id int, g int, v int, doc jsonb, tags int[]) PARTITION BY RANGE (id);')
        for n in range(1, self.parts + 1):
            out += self.part(n, False)
        out += self.both('ALTER TABLE @ DROP COLUMN junk;')
        out += self.rows(int(SPAN * (0.6 if self.quick else 1.3)))
        return out + ['VACUUM (ANALYZE) facts, facts_h, key_sets;']

    def ddl(self):
        r, out = self.r, []
        op = r.randrange(5)
        if op == 0:
            self.gen += 1
            name = f'x{self.gen}'
            out += self.both(f'ALTER TABLE @ ADD COLUMN {name} int DEFAULT {r.randint(1, 9)};')
            self.added.append(name)
        elif op == 1 and self.added:
            out += self.both(f'ALTER TABLE @ DROP COLUMN {self.added.pop(r.randrange(len(self.added)))};')
        elif op == 2:
            self.parts += 1
            out += self.part(self.parts, True)
        elif op == 3:
            out.append(f'VACUUM FULL facts_{r.randint(1, self.parts)};')
        return out

    def dml(self):
        r, out = self.r, []
        for _ in range(r.randint(3, 6)):
            op, lo = r.randrange(7), r.randint(0, max(self.next, 1))
            if op == 0:
                out += self.rows(r.randint(100, 900))
            elif op == 1:
                out += self.both(f'DELETE FROM @ WHERE id BETWEEN {lo} AND {lo + r.randint(10, 300)};')
            elif op == 2:
                out += self.both(f'UPDATE @ SET v = v + 1 WHERE id % {r.randint(40, 200)} = {r.randrange(40)};')
            elif op == 3 and self.added:
                out += self.both(f'UPDATE @ SET {r.choice(self.added)} = {r.randint(0, 50)} WHERE g = {r.randrange(6)} AND id % 5 = 0;')
            elif op == 4:
                p, t = r.randint(1, 60), r.randint(1, 4)
                out.append(r.choice([f'INSERT INTO key_sets VALUES ({p}, {t}) ON CONFLICT DO NOTHING;', f'DELETE FROM key_sets WHERE parent_id = {p};']))
            elif op == 5:
                out += self.both(f"UPDATE @ SET doc = jsonb_set(coalesce(doc, '{{}}'), '{{c}}', to_jsonb(id % 4)), tags = tags || {r.randint(0, 3)} WHERE parent_id = {r.randint(1, 50)};")
            else:
                out.append(r.choice(['VACUUM facts;', f"SELECT count(*) >= 0 FROM sift.maintain('facts_{r.randint(1, self.parts)}');", 'VACUUM key_sets;']))
        return out

    def settle(self):
        return ['VACUUM facts, key_sets;']

    def checks(self):
        r = self.r
        t, n, lo = r.randint(1, 4), r.choice([5, 50, 500]), r.randint(0, max(self.next, 1))
        sums = ''.join(f', sum({c})' for c in self.added)
        return [(q.replace('@', 'facts'), q.replace('@', 'facts_h')) for q in (
            f'SELECT * FROM @ WHERE id >= {lo} ORDER BY id LIMIT {n}',
            f'SELECT g, count(*), sum(v){sums} FROM @ GROUP BY g',
            f'SELECT count(*), sum(v), count(DISTINCT parent_id) FROM @ WHERE parent_id IN (SELECT parent_id FROM key_sets WHERE tenant_id = {t})',
            f'SELECT g, sum(v) FROM @ f WHERE EXISTS (SELECT 1 FROM key_sets k WHERE k.parent_id = f.parent_id AND k.tenant_id IN ({t}, {t % 4 + 1})) GROUP BY g',
            'SELECT m.key, count(*), sum(m.value::int) FROM @, jsonb_each_text(doc) m GROUP BY 1',
            'SELECT u, count(*) FROM @, unnest(tags) u GROUP BY u',
            f'SELECT g, count(*) FILTER (WHERE (doc->>\'a\')::int > 2), max(v) FROM @ WHERE id < {lo} GROUP BY g',
        )]

    def probes(self):
        return [('SELECT g, count(*), sum(v) FROM facts GROUP BY g', r'Sift Aggregate')]


if __name__ == '__main__':
    pgdiff.main(TblPart, 'tbl_part_delta', __doc__)
