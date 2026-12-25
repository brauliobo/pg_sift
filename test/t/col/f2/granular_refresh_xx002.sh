#!/usr/bin/env bash
# tap: pooled
# Regression for post-build refresh XX002 on valid granular partial indexes:
#   1. diff_preagg_dv_bits passing logical slice r.part.nrows instead of physical
#      dpart->hdr.nrows into sift_preagg_packed_dv after a resumable MORE step
#      carrying slices of a derived part with SEC_DELVEC.
#   2. can_unsettled_carry / sift_preagg_index_part checking only the first record
#      of a base part and stamping SIFT_DERIVED_UNSETTLED_DV onto a later record
#      that stores SEC_DELVEC (plus emit_carried_slice / sift_derived_split_dirty_part
#      preserving settled DV flags on carried slices under an unsettled DV).
#   3. Background async refresh + compaction + mixed base parts + exact heap parity
#      on both daily paired list_lookup and monthly wide 6-key score map shapes.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 12
node_init grxx 13 "autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.test_limits = 'f2_granule_rows=64'"
node_start grxx || bail "start failed"

sql grxx <<'SQL' >/dev/null || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;

CREATE FUNCTION public.budgeted_step(regclass, int, int, OUT more bool, OUT step_bytes bigint, OUT wal_bytes bigint, OUT busy bool)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';

CREATE FUNCTION public.except_all_parity(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE
	diff_cnt bigint;
BEGIN
	DROP TABLE IF EXISTS _on, _off;
	EXECUTE 'CREATE TEMP TABLE _on ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE _off ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = on;
	SELECT count(*) INTO diff_cnt FROM (
		(SELECT * FROM _on EXCEPT ALL SELECT * FROM _off)
		UNION ALL
		(SELECT * FROM _off EXCEPT ALL SELECT * FROM _on)
	) d;
	RETURN diff_cnt = 0;
END $$;

CREATE TABLE dim_hub (
	hub_id int PRIMARY KEY,
	bus text NOT NULL
);
CREATE TABLE dim_map (
	id int PRIMARY KEY,
	bus text NOT NULL,
	raw_a text NOT NULL,
	raw_b text NOT NULL,
	map_a text NOT NULL,
	map_b text NOT NULL,
	UNIQUE (bus, raw_a, raw_b)
);
CREATE INDEX dim_hub_j ON dim_hub USING sift_col (hub_id) WITH (track_changes = 'hub_id');
CREATE INDEX dim_map_j ON dim_map USING sift_col (id) WITH (track_changes = 'id');
INSERT INTO dim_hub SELECT i, 'B' || (i % 4) FROM generate_series(1, 32) i;
INSERT INTO dim_map
SELECT i, 'B' || (i / 16), 'A' || ((i / 4) % 4), 'B' || (i % 4),
       'MA' || ((i / 4) % 4), 'MB' || (i % 4)
FROM generate_series(0, 63) i;

CREATE TABLE telemetry (
	seq int PRIMARY KEY,
	hub_id int NOT NULL,
	tick date NOT NULL,
	active boolean NOT NULL,
	scores jsonb NOT NULL,
	items jsonb NOT NULL
);
CREATE INDEX telemetry_base ON telemetry USING sift_col (seq, hub_id, tick, active, scores, items)
WITH (
	key_order = 'hub_id, tick',
	paths = 'scores.* float8, items.pinned astext, items.list[]{raw_a astext, raw_b astext, tag astext, val float8}',
	preagg = 'off',
	track_changes = 'ctid'
);

INSERT INTO telemetry
SELECT i,
       1 + ((i - 1) / 64) % 32,
       DATE '2025-01-01' + (i % 60),
       (i % 10) <> 0,
       jsonb_build_object(
         'k1', (i % 10)::float8, 'k2', ((i + 1) % 10)::float8, 'k3', ((i + 2) % 10)::float8,
         'k4', ((i + 3) % 10)::float8, 'k5', ((i + 4) % 10)::float8, 'k6', ((i + 5) % 10)::float8
       ),
       jsonb_build_object('list', jsonb_build_array(
         jsonb_build_object('raw_a', 'A' || (i % 4), 'raw_b', 'B' || ((i / 4) % 4),
                            'tag', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neg' END,
                            'val', (i % 10)::float8)
       ))
FROM generate_series(1, 2048) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) telemetry;
SELECT sift._test_f2_stage_flush('telemetry_base');
SELECT bool_or(sift._test_f2_slab_flush('telemetry_base', part_id, key_lo))
FROM sift._test_f2_partitions('telemetry_base') WHERE has_slab;

-- Build clean granular partial index for Scenario 2 (unsettled carry after middle split)
CREATE INDEX CONCURRENTLY clean_prefix_pa ON telemetry USING sift_preagg (hub_id, date_trunc('month', tick::timestamp))
WITH (
	base = 'telemetry_base',
	unnest = 'scores.*',
	measures = 'avg(value), count(distinct seq), buckets(value, 3, 7), per_fact',
	granularity = 'granule',
	refresh = 'manual'
) WHERE active;

-- Settled delete BEFORE CIC of the two main shapes so both store SEC_DELVEC on build
DELETE FROM telemetry WHERE seq = 10;
VACUUM (FREEZE) telemetry;

CREATE INDEX CONCURRENTLY daily_lookup_pa ON telemetry USING sift_preagg (hub_id, tick)
WITH (
	base = 'telemetry_base',
	unnest = 'items.list',
	dims = 'map_a, map_b',
	element_enum = 'tag',
	measures = 'avg(val), count(val), buckets(val, 3, 7), per_fact',
	list_lookup = 'hub_id -> dim_hub(hub_id, bus) | dim_map(bus, raw_a=raw_a, raw_b=raw_b) -> (map_a, map_b) where map_a IS NOT NULL bypass items.pinned',
	granularity = 'granule',
	refresh = 'manual'
) WHERE active;

CREATE INDEX CONCURRENTLY monthly_wide_pa ON telemetry USING sift_preagg (hub_id, date_trunc('month', tick::timestamp))
WITH (
	base = 'telemetry_base',
	unnest = 'scores.*',
	measures = 'avg(value), count(distinct seq), buckets(value, 3, 7), per_fact',
	granularity = 'granule',
	refresh = 'manual'
) WHERE active;
SQL

DAILY_Q="SELECT m.map_a, m.map_b, e->>'tag' AS tag, count(*) AS cnt, avg((e->>'val')::float8) AS mean
FROM telemetry t
JOIN dim_hub h ON h.hub_id = t.hub_id
CROSS JOIN LATERAL jsonb_array_elements(t.items->'list') e
JOIN dim_map m ON m.bus = h.bus AND m.raw_a = e->>'raw_a' AND m.raw_b = e->>'raw_b'
WHERE t.active AND m.map_a IS NOT NULL AND t.tick BETWEEN DATE '2025-01-01' AND DATE '2025-03-31'
GROUP BY 1, 2, 3 ORDER BY 1, 2, 3"

MONTHLY_Q="SELECT date_trunc('month', t.tick::timestamp) AS mo, m.key,
       avg((m.value #>> '{}')::float8) AS mean,
       count(DISTINCT t.seq) AS uniq_seq,
       count(DISTINCT t.seq) FILTER (WHERE (m.value #>> '{}')::float8 >= 7) AS high_seq
FROM telemetry t
CROSS JOIN LATERAL jsonb_each(t.scores) m
WHERE t.active
GROUP BY 1, 2 ORDER BY 1, 2"

# --- Scenario 1: logical slice + SEC_DELVEC across bounded MORE step + cold reopen ---
# Delete an active row (seq % 10 <> 0) so predicate-excluded carry does not skip the rebuild.
sql grxx <<'SQL' >/dev/null || bail "scenario 1 delete failed"
DELETE FROM telemetry WHERE seq = 701;
VACUUM (FREEZE) telemetry;
SQL

s1_more=$(sql grxx <<'SQL'
SET max_parallel_maintenance_workers = 0;
SELECT (SELECT more FROM public.budgeted_step('daily_lookup_pa', 10, 100000000))
   AND (SELECT more FROM public.budgeted_step('monthly_wide_pa', 10, 100000000));
SQL
) || bail "scenario 1 budgeted step failed"
check "scenario 1: budgeted_step genuinely yields MORE on both shapes" test "$s1_more" = "t"

# Cold reopen: fresh backend reads status, health, then resumes maintain + check + parity
s1_ok=$(sql grxx <<SQL
SET sift.enable_agg = on;
SET sift.agg_force = on;
SELECT (SELECT state FROM sift.status('daily_lookup_pa')) = 'ready'
   AND (SELECT state FROM sift.status('monthly_wide_pa')) = 'ready'
   AND NOT EXISTS (SELECT 1 FROM sift.health('daily_lookup_pa') WHERE severity = 'error')
   AND NOT EXISTS (SELECT 1 FROM sift.health('monthly_wide_pa') WHERE severity = 'error')
   AND (SELECT NOT busy FROM sift.maintain('daily_lookup_pa'))
   AND (SELECT NOT busy FROM sift.maintain('monthly_wide_pa'))
   AND (SELECT dirty_granules FROM sift.status('daily_lookup_pa')) = 0
   AND (SELECT dirty_granules FROM sift.status('monthly_wide_pa')) = 0
   AND (SELECT count(*) FROM sift.check('daily_lookup_pa', true)) = 0
   AND (SELECT count(*) FROM sift.check('monthly_wide_pa', true)) = 0
   AND public.except_all_parity(\$\$${DAILY_Q}\$\$)
   AND public.except_all_parity(\$\$${MONTHLY_Q}\$\$);
SQL
) || bail "scenario 1 resume failed"
check "scenario 1: cold reopen status/health, resumed maintain, check, and heap parity pass" test "$s1_ok" = "t"

# --- Scenario 1b: explicit prefix-only (first_granule = 0) and suffix-only (first_granule > 0) slices with SEC_DELVEC ---
s1b_prefix=$(sql grxx <<SQL
SET max_parallel_maintenance_workers = 0;
CREATE INDEX CONCURRENTLY prefix_slice_pa ON telemetry USING sift_preagg (hub_id, date_trunc('month', tick::timestamp))
WITH (
	base = 'telemetry_base',
	unnest = 'scores.*',
	measures = 'avg(value), count(distinct seq), buckets(value, 3, 7), per_fact',
	granularity = 'granule',
	refresh = 'manual'
) WHERE active;
DELETE FROM telemetry WHERE seq = 2040;
VACUUM (FREEZE) telemetry;
SELECT NOT busy FROM sift.maintain('prefix_slice_pa') \g /dev/null
DELETE FROM telemetry WHERE seq = 100;
VACUUM (FREEZE) telemetry;
SELECT more FROM public.budgeted_step('prefix_slice_pa', 10, 100000000) \g /dev/null
SET sift.enable_agg = on;
SET sift.agg_force = on;
SELECT (SELECT NOT busy FROM sift.maintain('prefix_slice_pa'))
   AND (SELECT dirty_granules FROM sift.status('prefix_slice_pa')) = 0
   AND (SELECT count(*) FROM sift.check('prefix_slice_pa', true)) = 0
   AND public.except_all_parity(\$\$${MONTHLY_Q}\$\$);
DROP INDEX prefix_slice_pa;
SQL
) || bail "scenario 1b prefix slice failed"
check "scenario 1b: shorter prefix slice (first_granule = 0) with SEC_DELVEC passes maintain, check, and parity" test "$s1b_prefix" = "t"

s1b_suffix=$(sql grxx <<SQL
SET max_parallel_maintenance_workers = 0;
CREATE INDEX CONCURRENTLY suffix_slice_pa ON telemetry USING sift_preagg (hub_id, date_trunc('month', tick::timestamp))
WITH (
	base = 'telemetry_base',
	unnest = 'scores.*',
	measures = 'avg(value), count(distinct seq), buckets(value, 3, 7), per_fact',
	granularity = 'granule',
	refresh = 'manual'
) WHERE active;
DELETE FROM telemetry WHERE seq = 1;
VACUUM (FREEZE) telemetry;
SELECT NOT busy FROM sift.maintain('suffix_slice_pa') \g /dev/null
DELETE FROM telemetry WHERE seq = 1900;
VACUUM (FREEZE) telemetry;
SELECT more FROM public.budgeted_step('suffix_slice_pa', 10, 100000000) \g /dev/null
SET sift.enable_agg = on;
SET sift.agg_force = on;
SELECT (SELECT NOT busy FROM sift.maintain('suffix_slice_pa'))
   AND (SELECT dirty_granules FROM sift.status('suffix_slice_pa')) = 0
   AND (SELECT count(*) FROM sift.check('suffix_slice_pa', true)) = 0
   AND public.except_all_parity(\$\$${MONTHLY_Q}\$\$);
DROP INDEX suffix_slice_pa;
SQL
) || bail "scenario 1b suffix slice failed"
check "scenario 1b: shorter suffix slice (first_granule > 0) with SEC_DELVEC passes maintain, check, and parity" test "$s1b_suffix" = "t"

# --- Scenario 2: clean prefix + settled middle split + held snapshot + unsettled delete ---
sql grxx "SELECT sift.maintain('clean_prefix_pa')" >/dev/null || bail "clean_prefix_pa split refresh failed"
check "scenario 2: clean_prefix_pa passes check after middle split" \
	test "$(sql grxx "SELECT count(*) FROM sift.check('clean_prefix_pa', true)")" = "0"

d=$(dir grxx)
sess_open grxx snap
sess_say snap "BEGIN ISOLATION LEVEL REPEATABLE READ;"
sess_say snap "SELECT count(*) FROM telemetry;"
sess_say snap "\\echo pinned"
wait_for "grep -qx 'pinned' '$d/snap.out'" 10 || bail "snapshot holder failed"

# Unsettled delete (64 rows) folded via bitmap scan while snapshot is held;
# exercise both serial and parallel maintain on all three indexes
s2_under=$(sql grxx <<SQL
DELETE FROM telemetry WHERE seq BETWEEN 1201 AND 1264;
BEGIN;
SET LOCAL enable_seqscan = off;
SET LOCAL enable_indexscan = off;
SET LOCAL enable_bitmapscan = on;
SET LOCAL sift.enable_agg = off;
SELECT count(*) FROM telemetry WHERE hub_id > 0 AND tick >= DATE '2025-01-01' \g /dev/null
COMMIT;
SET max_parallel_maintenance_workers = 0;
SELECT (SELECT NOT busy FROM sift.maintain('clean_prefix_pa'))
   AND (SELECT NOT busy FROM sift.maintain('daily_lookup_pa'));
SQL
) || bail "scenario 2 serial maintain under unsettled failed"
check "scenario 2: serial maintain under unsettled DV succeeds" test "$s2_under" = "t"

s2_par=$(sql grxx <<'SQL'
SET max_parallel_maintenance_workers = 2;
SELECT (SELECT NOT busy FROM sift.maintain('monthly_wide_pa'))
   AND (SELECT count(*) FROM sift.check('clean_prefix_pa', true)) = 0
   AND (SELECT count(*) FROM sift.check('daily_lookup_pa', true)) = 0
   AND (SELECT count(*) FROM sift.check('monthly_wide_pa', true)) = 0;
SQL
) || bail "scenario 2 parallel maintain/check under unsettled failed"
check "scenario 2: parallel maintain and sift.check pass under unsettled DV" test "$s2_par" = "t"

sess_say snap "COMMIT;"
sess_close snap

s2_post=$(sql grxx <<SQL
VACUUM (FREEZE) telemetry;
SET sift.enable_agg = on;
SET sift.agg_force = on;
SELECT (SELECT NOT busy FROM sift.maintain('clean_prefix_pa'))
   AND (SELECT NOT busy FROM sift.maintain('daily_lookup_pa'))
   AND (SELECT NOT busy FROM sift.maintain('monthly_wide_pa'))
   AND (SELECT count(*) FROM sift.check('clean_prefix_pa', true)) = 0
   AND (SELECT count(*) FROM sift.check('daily_lookup_pa', true)) = 0
   AND (SELECT count(*) FROM sift.check('monthly_wide_pa', true)) = 0
   AND public.except_all_parity(\$\$${DAILY_Q}\$\$)
   AND public.except_all_parity(\$\$${MONTHLY_Q}\$\$);
SQL
) || bail "scenario 2 post-release resume failed"
check "scenario 2: post-snapshot VACUUM, maintain, check, and heap parity pass" test "$s2_post" = "t"

# --- Scenario 3: mixed old/new base parts + compaction + background async refresh ---
sql grxx <<'SQL' >/dev/null || bail "scenario 3 setup failed"
ALTER INDEX daily_lookup_pa SET (refresh = 'async', refresh_delay = 0);
ALTER INDEX monthly_wide_pa SET (refresh = 'async', refresh_delay = 0);

INSERT INTO telemetry
SELECT i,
       1 + ((i - 1) / 64) % 32,
       DATE '2025-02-01' + (i % 50),
       (i % 7) <> 0,
       jsonb_build_object(
         'k1', (i % 10)::float8, 'k2', ((i + 2) % 10)::float8, 'k3', ((i + 4) % 10)::float8,
         'k4', ((i + 1) % 10)::float8, 'k5', ((i + 3) % 10)::float8, 'k6', ((i + 5) % 10)::float8
       ),
       jsonb_build_object('list', jsonb_build_array(
         jsonb_build_object('raw_a', 'A' || (i % 4), 'raw_b', 'B' || ((i / 4) % 4),
                            'tag', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neg' END,
                            'val', (i % 10)::float8)
       ))
FROM generate_series(2049, 2560) i;
DELETE FROM telemetry WHERE seq IN (2100, 2200, 1500);
VACUUM (FREEZE) telemetry;
SELECT sift._test_f2_stage_flush('telemetry_base');
SELECT bool_or(sift._test_f2_slab_flush('telemetry_base', part_id, key_lo))
FROM sift._test_f2_partitions('telemetry_base') WHERE has_slab;
SELECT count(*) FROM (SELECT * FROM sift._test_f2_partitions('telemetry_base') WHERE l0_parts > 0) p
CROSS JOIN LATERAL sift._test_f2_compact('telemetry_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('telemetry_base', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE c.done;
SQL

async_caught_up() {
	sql grxx "SELECT (SELECT dirty_granules FROM sift.status('daily_lookup_pa')) = 0
		AND (SELECT dirty_granules FROM sift.status('monthly_wide_pa')) = 0
		AND (SELECT state FROM sift.status('daily_lookup_pa')) = 'ready'
		AND (SELECT state FROM sift.status('monthly_wide_pa')) = 'ready'
		AND (SELECT last_ok IS NOT NULL FROM sift.worker_history('daily_lookup_pa'))
		AND (SELECT last_ok IS NOT NULL FROM sift.worker_history('monthly_wide_pa'))"
}
check "scenario 3: background async refresh catches up both granular partial shapes" \
	wait_for '[[ $(async_caught_up) == t ]]' 15

s3_fails=$(sql grxx "SELECT (SELECT failures_total FROM sift.worker_history('daily_lookup_pa'))
	+ (SELECT failures_total FROM sift.worker_history('monthly_wide_pa'))") || bail "worker_history failed"
check "scenario 3: zero background refresh failures on both shapes" test "$s3_fails" = "0"

s3_check=$(sql grxx <<'SQL'
SELECT (SELECT count(*) FROM sift.check('daily_lookup_pa', true)) = 0
   AND (SELECT count(*) FROM sift.check('monthly_wide_pa', true)) = 0;
SQL
) || bail "scenario 3 check failed"
check "scenario 3: sift.check clean after async refresh and compaction" test "$s3_check" = "t"

s3_parity=$(sql grxx <<SQL
SET sift.enable_agg = on;
SET sift.agg_force = on;
SELECT public.except_all_parity(\$\$${DAILY_Q}\$\$)
   AND public.except_all_parity(\$\$${MONTHLY_Q}\$\$);
SQL
) || bail "scenario 3 parity failed"
check "scenario 3: exact EXCEPT ALL heap parity on both shapes after async refresh" test "$s3_parity" = "t"
