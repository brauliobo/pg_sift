#!/usr/bin/env python3
"""Differential fuzz of a scope of two paths (docs/COL-SCOPE.md) against the join over its source tables, under journal DML and REPEATABLE READ.

  test/fuzz/scope_twohop.py [--seeds 1-4] [--rounds 6] [--quick] [--out DIR] [--keep]

The fixture of test/t/lib/twohop.bash at the size of the seed: grants by member and by group and the memberships, each with a partial unique btree
(WHERE deleted_at IS NULL) and a tracked sift_col journal, and the facts hop_events with the scope index hop_col
(tenant_id: dim_a_id -> grants(dim_a_id, tenant_id) | grants(group_id, tenant_id) via memberships(group_id, dim_a_id)). Rounds REINDEX the scope index
(plain or CONCURRENTLY) while no one reads, then, while a REPEATABLE READ reader holds its snapshot, grant, soft-delete, restore and hard-delete grants of
members and of groups, move members between groups, insert, update and delete facts, VACUUM and sift.maintain. The checks are sift.in_scope over one
tenant, a set of tenants (a member of two counted once) and a top-N, read through the scope (sift.agg_force) against the same answers of the join over
the view hop_pairs with sift off (test/fuzz/pgdiff.py). Needs the test library (pg_sift_test: sift.in_scope).
"""
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import pgdiff  # noqa: E402

SCOPE = ('tenant_id: dim_a_id -> grants(dim_a_id, tenant_id) | grants(group_id, tenant_id) via memberships(group_id, dim_a_id) max_multiplicity(64)')
IN = "sift.in_scope('hop_col'::regclass, 'tenant_id', e.dim_a_id, {})"


class TwoHop(pgdiff.Case):
    extensions = ('pg_sift', 'pg_sift_test')

    def __init__(self, seed, quick):
        super().__init__(seed, quick)
        self.n = 3000 if quick else 8000
        self.next = self.n + 1

    def setup(self):
        return [
            'CREATE TABLE grants (id serial PRIMARY KEY, tenant_id int NOT NULL, dim_a_id int, group_id int, deleted_at timestamptz, '
            'CHECK (dim_a_id IS NULL OR group_id IS NULL)) WITH (autovacuum_enabled = false);',
            'CREATE UNIQUE INDEX grants_direct ON grants (dim_a_id, tenant_id) WHERE deleted_at IS NULL;',
            'CREATE UNIQUE INDEX grants_group ON grants (group_id, tenant_id) WHERE deleted_at IS NULL;',
            'CREATE TABLE memberships (id serial PRIMARY KEY, group_id int NOT NULL, dim_a_id int NOT NULL, deleted_at timestamptz) WITH (autovacuum_enabled = false);',
            'CREATE UNIQUE INDEX memberships_active ON memberships (group_id, dim_a_id) WHERE deleted_at IS NULL;',
            'INSERT INTO memberships (group_id, dim_a_id) SELECT 1 + m % 12, m FROM generate_series(1, 200) m;',
            'INSERT INTO memberships (group_id, dim_a_id) SELECT 1 + (m * 5) % 12, m FROM generate_series(1, 200) m WHERE m % 4 = 0 ON CONFLICT DO NOTHING;',
            'INSERT INTO grants (tenant_id, dim_a_id) SELECT 1 + (m * 31 + j * 13) % 16, m FROM generate_series(1, 200) m, generate_series(0, 2) j '
            'WHERE j < m % 4 AND m NOT BETWEEN 100 AND 109 ON CONFLICT DO NOTHING;',
            'INSERT INTO grants (tenant_id, group_id) SELECT 1 + (g * 5 + j * 3) % 16, g FROM generate_series(1, 12) g, generate_series(0, 1) j ON CONFLICT DO NOTHING;',
            "CREATE INDEX grants_by_member ON grants USING sift_col (dim_a_id, tenant_id) WITH (track_changes = 'ctid');",
            "CREATE INDEX grants_by_group ON grants USING sift_col (group_id, tenant_id) WITH (track_changes = 'ctid');",
            "CREATE INDEX memberships_by_member ON memberships USING sift_col (dim_a_id, group_id) WITH (track_changes = 'ctid');",
            'CREATE TABLE hop_events (id int PRIMARY KEY, dim_a_id int, created_at timestamptz, v int) WITH (autovacuum_enabled = false);',
            self.facts(1, self.n),
            'CREATE VIEW hop_pairs (dim_a_id, tenant_id) AS SELECT dim_a_id, tenant_id FROM grants WHERE deleted_at IS NULL AND dim_a_id IS NOT NULL '
            'UNION SELECT m.dim_a_id, g.tenant_id FROM grants g JOIN memberships m ON m.group_id = g.group_id WHERE g.deleted_at IS NULL AND m.deleted_at IS NULL;',
            f"CREATE INDEX hop_col ON hop_events USING sift_col (id, dim_a_id, created_at, v) WITH (scope = '{SCOPE}');",
            'VACUUM (FREEZE, ANALYZE) hop_events, grants, memberships;',
        ]

    def facts(self, lo, hi):
        return (f"INSERT INTO hop_events SELECT i, CASE WHEN i % 97 = 0 THEN NULL WHEN i % 89 = 0 THEN 999 ELSE 1 + (i * {self.r.choice([7919, 31, 613])}) % 210 END, "
                f"timestamptz '2026-01-01' + (i % 300) * interval '1 day', i % 10 FROM generate_series({lo}, {hi}) i;")

    def ddl(self):
        return [self.r.choice(['REINDEX INDEX hop_col;', 'REINDEX INDEX CONCURRENTLY hop_col;'])] if self.r.random() < 0.4 else []

    def dml(self):
        r, out = self.r, []
        for _ in range(r.randint(3, 7)):
            op, m, g, t = r.randrange(9), r.randint(1, 210), r.randint(1, 12), r.randint(1, 16)
            if op == 0:
                out.append(f'INSERT INTO grants (tenant_id, dim_a_id) VALUES ({t}, {m}) ON CONFLICT (dim_a_id, tenant_id) WHERE deleted_at IS NULL DO NOTHING;')
            elif op == 1:
                out.append(f'INSERT INTO grants (tenant_id, group_id) VALUES ({t}, {g}) ON CONFLICT (group_id, tenant_id) WHERE deleted_at IS NULL DO NOTHING;')
            elif op == 2:
                out.append(f"UPDATE grants SET deleted_at = now() WHERE deleted_at IS NULL AND (dim_a_id = {m} OR group_id = {g}) AND id % 2 = {r.randrange(2)};")
            elif op == 3:
                out.append(f'DELETE FROM grants WHERE tenant_id = {t} AND id % 3 = {r.randrange(3)};')
            elif op == 4:
                out.append(f'UPDATE memberships SET deleted_at = now() WHERE deleted_at IS NULL AND dim_a_id = {m};')
                out.append(f'INSERT INTO memberships (group_id, dim_a_id) VALUES ({g}, {m}) ON CONFLICT (group_id, dim_a_id) WHERE deleted_at IS NULL DO NOTHING;')
            elif op == 5:
                out.append(self.facts(self.next, self.next + r.randint(20, 400)))
                self.next += 401
            elif op == 6:
                lo = r.randint(1, self.next)
                out.append(f'DELETE FROM hop_events WHERE id BETWEEN {lo} AND {lo + r.randint(10, 300)};')
            elif op == 7:
                out.append(f'UPDATE hop_events SET dim_a_id = {m}, v = v + 1 WHERE id % {r.randint(20, 90)} = {r.randrange(20)};')
            else:
                out.append(r.choice(['VACUUM hop_events, grants, memberships;', "SELECT count(*) >= 0 FROM sift.maintain('hop_col');", 'VACUUM grants;']))
        return out

    def settle(self):
        return ['VACUUM hop_events, grants, memberships;']

    def checks(self):
        r = self.r
        k, ks = r.randint(1, 17), sorted(r.sample(range(1, 18), r.randint(2, 4)))
        n = r.choice([1, 20, 200])
        arr = f"ARRAY[{', '.join(map(str, ks + ks[:1]))}]::int8[]"
        pairs = f"SELECT dim_a_id FROM hop_pairs WHERE tenant_id = {k}"
        return [
            (f'SELECT count(*), sum(v), min(id), count(DISTINCT dim_a_id) FROM hop_events e WHERE {IN.format(k)}',
             f'SELECT count(*), sum(v), min(id), count(DISTINCT dim_a_id) FROM hop_events e WHERE e.dim_a_id IN ({pairs})'),
            (f'SELECT count(*), sum(v) FROM hop_events e WHERE {IN.format(arr)}',
             f"SELECT count(*), sum(v) FROM hop_events e WHERE EXISTS (SELECT 1 FROM hop_pairs s WHERE s.dim_a_id = e.dim_a_id AND s.tenant_id IN ({', '.join(map(str, ks))}))"),
            (f'SELECT id FROM hop_events e WHERE {IN.format(k)} ORDER BY created_at DESC, id DESC LIMIT {n}',
             f'SELECT id FROM hop_events e WHERE e.dim_a_id IN ({pairs}) ORDER BY created_at DESC, id DESC LIMIT {n}'),
            (f'SELECT date_trunc(\'month\', created_at), count(*) FROM hop_events e WHERE {IN.format(k)} AND v < 5 GROUP BY 1',
             f"SELECT date_trunc('month', created_at), count(*) FROM hop_events e WHERE e.dim_a_id IN ({pairs}) AND v < 5 GROUP BY 1"),
        ]

    def probes(self):
        return [(f'SELECT count(*) FROM hop_events e WHERE {IN.format(5)}', r'Scope Index: hop_col')]


if __name__ == '__main__':
    pgdiff.main(TwoHop, 'scope_twohop', __doc__)
