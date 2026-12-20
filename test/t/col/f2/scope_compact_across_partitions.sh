#!/usr/bin/env bash
# tap: pooled
# Regression test for cross-partition compaction during Format 2.1 scope v3
# handoff remap:
#   Two partitions whose parts compact into one, followed by a meas-only
#   refresh/repair and VACUUM, must include retired-run owner partitions in
#   plan_handoff_v3 so L1/L2 refs are remapped/retired and sift_f2s_slot_of
#   never sees a granule outside its section.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 3
node_init cap 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
min_parallel_table_scan_size = 0
max_worker_processes = 8
max_parallel_workers = 4
max_parallel_maintenance_workers = 2
max_parallel_workers_per_gather = 0"
node_start cap || bail "start failed"

sql cap "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

node_psql cap <<'SQL' >/dev/null || bail "fixture setup failed"
SET TimeZone = 'UTC';
SET jit = off;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET sift.format_version = '2.1';
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '8MB';
SET sift.test_limits = 'f2_granule_rows=256,rowbuf_rows=8000';

CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);

INSERT INTO entity_groups
SELECT e, 1 + ((e - 1) % 8) FROM generate_series(1, 160) e
UNION
SELECT e, 1 + ((e * 3) % 8) FROM generate_series(1, 160) e WHERE e % 4 = 0;

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	excl_col timestamptz,
	dim_a int2 NOT NULL,
	dim_b text NOT NULL,
	metric_1 float8 NOT NULL,
	metric_2 int NOT NULL,
	dims jsonb NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT
	i,
	1 + ((i * 37) % 160),
	timestamptz '2024-01-01 00:00:00+00' + ((i % 180) * interval '1 day') + ((i % 86400) * interval '1 second'),
	CASE WHEN i % 33 = 0 THEN timestamptz '2024-12-31 00:00:00+00' ELSE NULL END,
	(i % 8)::int2,
	'cat_' || (i % 10)::text,
	((i % 40) + 1) * 0.5,
	(i % 97) + 1,
	jsonb_build_object('tier', 't' || (i % 6)::text),
	jsonb_build_object('m0', ((i % 20) + 1) * 0.5, 'm1', ((i % 16) + 1) * 0.25)
FROM generate_series(1, 40000) i;

VACUUM (FREEZE, ANALYZE) entity_groups, facts;

CREATE INDEX facts_idx ON facts USING sift_col (
	id, entity_id, event_date, excl_col, dim_a, dim_b, metric_1, metric_2, dims, metrics
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'dims.tier text, metrics.* float8',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	track_changes = 'ctid'
);
SQL

# Phase 1: deletes + pair edits + first refresh (creates remapped parts across partitions).
node_psql cap <<'SQL' >/dev/null || bail "phase 1 failed"
SET TimeZone = 'UTC';
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET sift.format_version = '2.1';

DELETE FROM facts
WHERE entity_id IN (SELECT entity_id FROM entity_groups WHERE group_id = 1)
  AND id % 2 = 0;
VACUUM facts;

INSERT INTO entity_groups
SELECT e, 1 FROM generate_series(1, 160) e
WHERE NOT EXISTS (SELECT 1 FROM entity_groups g WHERE g.entity_id = e AND g.group_id = 1)
LIMIT 70;

SELECT sift._test_f2_scope_refresh('facts_idx');
SQL
check "phase 1 deletes, pair edits, and first refresh succeeded" true

# Phase 2: append rows + VACUUM (compacts across partitions) + second refresh + VACUUM.
out=$(node_psql cap <<'SQL'
SET TimeZone = 'UTC';
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET sift.format_version = '2.1';

INSERT INTO facts
SELECT
	50000 + i,
	2 + ((i % 10) * 8),
	timestamptz '2024-07-01 00:00:00+00' + ((i % 25) * interval '1 day'),
	CASE WHEN i % 25 = 0 THEN timestamptz '2024-12-31 00:00:00+00' ELSE NULL END,
	(i % 8)::int2,
	'cat_' || (i % 10)::text,
	((i % 30) + 1) * 0.5,
	(i % 50) + 1,
	jsonb_build_object('tier', 't' || (i % 6)::text),
	jsonb_build_object('m0', 2.5, 'm1', 1.25)
FROM generate_series(1, 1200) i;

VACUUM facts;
SELECT sift._test_f2_scope_refresh('facts_idx');
VACUUM facts;
SELECT 'CHK|' || count(*) FROM sift.check('facts_idx', true);
SQL
) || bail "phase 2 compact/refresh/vacuum failed"

chk=$(sed -n 's/^CHK|//p' <<<"$out" | tail -n 1)
check "sift.check(true) = 0 after cross-partition compact, refresh, and VACUUM (chk=$chk)" test "${chk:-9}" -eq 0

sql cap "DROP TABLE facts, entity_groups" >/dev/null || bail "cleanup failed"
traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal' <(node_log cap) || true)
check "server log has 0 TRAP/PANIC/signal crashes ($traps)" test "$traps" -eq 0

finish
