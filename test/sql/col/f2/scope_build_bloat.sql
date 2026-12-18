-- Regression test for parallel multi-dim + multi-measure scope summary build
-- temp-file and cube bloat (col/f2/cube/{cubewire,evict,pool}.c, col/f2/scope/{dims,build_par}.c):
-- compares a no-dim baseline against an 8-dim + 10-map-metric parallel CONCURRENTLY build,
-- asserting bounded temp_bytes growth, bounded scope/index size vs base parts,
-- Sift Scope Summary plan usage, and exact query parity vs seqscan.
\set ON_ERROR_STOP on
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);

-- 800 entities across 100 groups (8 entities per group, plus 20% cross-group overlap)
INSERT INTO entity_groups
SELECT e, 1 + (e - 1) % 100 FROM generate_series(1, 800) e
UNION
SELECT e, 1 + ((e * 7) % 100) FROM generate_series(1, 800) e WHERE e % 5 = 0;

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	flag_a bool NOT NULL,
	flag_b bool NOT NULL,
	kind_id int2 NOT NULL,
	status_id int2 NOT NULL,
	code text NOT NULL,
	region text NOT NULL,
	val1 float8 NOT NULL,
	val2 float8 NOT NULL,
	attrs jsonb NOT NULL,
	items jsonb NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false, parallel_workers = 2);

-- 60,000 rows across 100 groups x 36 months x 8 low-card dims + 10 sparse JSONB map metrics (2 active/row)
INSERT INTO facts
SELECT
	i,
	1 + ((i * 257) % 800),
	date '2022-01-01' + (((i * 11) % 36) || ' months')::interval + ((i % 25) || ' days')::interval,
	(i % 2 = 0),
	(i % 3 = 0),
	(i % 12)::int2,
	(i % 24)::int2,
	'c' || lpad((i % 20)::text, 2, '0'),
	'r' || lpad((i % 30)::text, 2, '0'),
	((i % 50) + 1) * 0.5,
	((i % 40) + 1) * 0.25,
	jsonb_build_object('tier', 't' || (i % 8)),
	CASE i % 4
		WHEN 0 THEN '[{"kind":"alpha"}]'::jsonb
		WHEN 1 THEN '[{"kind":"beta"}]'::jsonb
		WHEN 2 THEN '[{"kind":"alpha"},{"kind":"gamma"}]'::jsonb
		ELSE '[]'::jsonb
	END,
	jsonb_build_object(
		'm' || lpad(((i % 10))::text, 2, '0'), ((i % 29) + 1) * 0.5,
		'm' || lpad((((i + 3) % 10))::text, 2, '0'), ((i % 19) + 1) * 0.25
	)
FROM generate_series(1, 60000) i; -- 60k rows spans 4+ parallel parts x 100 groups x 36 months to exercise parallel scope build and spilling

VACUUM (FREEZE, ANALYZE) facts, entity_groups;

CREATE FUNCTION pg_temp.db_temp_bytes() RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE b bigint;
BEGIN
	PERFORM pg_stat_clear_snapshot();
	SELECT temp_bytes INTO b FROM pg_stat_database WHERE datname = current_database();
	RETURN b;
END $$;

CREATE FUNCTION pg_temp.plan_uses_summary(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE p jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO p;
	RETURN jsonb_path_exists(p, '$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")')
		AND jsonb_path_exists(p, '$.**."Scope Source" ? (@ == "Stored summary")');
END $$;

CREATE FUNCTION pg_temp.same_rows(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE a jsonb; b jsonb;
BEGIN
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO b;
	SET LOCAL sift.enable_agg = on;
	RETURN a IS NOT DISTINCT FROM b;
END $$;

SET max_parallel_maintenance_workers = 2;
SET min_parallel_table_scan_size = 0;
SET maintenance_work_mem = '32MB';
SET sift.test_limits = 'f2_granule_rows=256,rowbuf_rows=15000,scope_pool_inline=65536';

-- 1. Baseline: no-dim parallel CONCURRENTLY build
DO $$ BEGIN PERFORM pg_stat_force_next_flush(); END $$;
SELECT pg_temp.db_temp_bytes() AS t0 \gset
CREATE INDEX CONCURRENTLY facts_nodim_idx ON facts USING sift_col (
	entity_id, event_date, val1, val2, metrics
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'metrics.* float8',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	track_changes = 'ctid'
);
DO $$ BEGIN PERFORM pg_stat_force_next_flush(); END $$;
SELECT pg_temp.db_temp_bytes() - :t0 AS nodim_temp_bytes,
       (SELECT sum(bytes) FROM sift.parts('facts_nodim_idx')) AS nodim_parts_bytes,
       (SELECT bytes FROM sift.scope_stats('facts_nodim_idx')) AS nodim_scope_bytes,
       pg_relation_size('facts_nodim_idx') AS nodim_idx_bytes \gset

DROP INDEX facts_nodim_idx;

-- 2. Multi-dim + rollup + 10 sparse map metrics parallel CONCURRENTLY build
DO $$ BEGIN PERFORM pg_stat_force_next_flush(); END $$;
SELECT pg_temp.db_temp_bytes() AS t1 \gset
CREATE INDEX CONCURRENTLY facts_dim_idx ON facts USING sift_col (
	entity_id, event_date,
	flag_a, flag_b, kind_id, status_id, code, region,
	val1, val2, attrs, items, metrics
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'attrs.tier text, items[]{kind text}, metrics.* float8',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	track_changes = 'ctid'
);
DO $$ BEGIN PERFORM pg_stat_force_next_flush(); END $$;
SELECT pg_temp.db_temp_bytes() - :t1 AS dim_temp_bytes,
       (SELECT sum(bytes) FROM sift.parts('facts_dim_idx')) AS dim_parts_bytes,
       (SELECT bytes FROM sift.scope_stats('facts_dim_idx')) AS dim_scope_bytes,
       pg_relation_size('facts_dim_idx') AS dim_idx_bytes,
       (SELECT count(*) FROM sift.parts('facts_dim_idx')) AS dim_nparts \gset

-- a concurrent build reads from the summary once the maintenance step seals its tracking (sift_f2_deletes_heard)
SELECT sift._test_f2_track_seal_step('facts_dim_idx', true, NULL) AS sealed;

-- Confirm the participants built the summary (after the parts, or fused into their merge) and parts were multi-part
SELECT :dim_nparts >= 2 AS multi_part,
       (regexp_match(sift._test_f2_scope_info('facts_dim_idx', 0), 'parallel=([0-9]+)'))[1]::bigint +
       (regexp_match(sift._test_f2_scope_info('facts_dim_idx', 0), 'fused=([0-9]+)'))[1]::bigint >= 1 AS used_parallel_scope;

-- Growth-factor assertions (flushed leader + worker temp_bytes under forced 64 KB inline pool + O(1 key) streaming emit + CIC).
-- The dims are measured against the no-dim index of the same layout: key-range parts are clustered by key, and a summary
-- clustered by key routes each part, so its size and build temp follow the part layout, not only the dims.
--   temp_bytes <= max(10.0 * nodim temp_bytes, base parts bytes)
--   live size (parts + active scope) <= 3.0 * nodim live size
--   final CIC index relation size (parts + active + prebuilt scope) <= 3.5 * base parts bytes
--   scope summary bytes <= 4.0 * nodim scope summary bytes
SELECT
	(:nodim_temp_bytes = 0 OR :dim_temp_bytes <= GREATEST(:nodim_temp_bytes * 10, :dim_parts_bytes)) AS temp_bounded_vs_nodim,
	(:dim_parts_bytes + :dim_scope_bytes) <= (:nodim_parts_bytes + :nodim_scope_bytes) * 3 AS live_size_bounded,
	:dim_idx_bytes <= (:dim_parts_bytes * 7) / 2 AS idx_size_bounded,
	:dim_scope_bytes <= :nodim_scope_bytes * 4 AS scope_size_bounded;

-- 3. Dim, rollup, and monthly queries use Sift Scope Summary and match seqscan exactly
\set q_dim 'SELECT f.flag_a, count(*), sum(f.val1), sum((f.metrics->>''m00'')::float8) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 7 GROUP BY f.flag_a ORDER BY f.flag_a'
SELECT pg_temp.plan_uses_summary(:'q_dim') AS dim_plan_ok,
       pg_temp.same_rows(:'q_dim') AS dim_parity_ok;

\set q_rollup 'SELECT count(*), sum(f.val1), sum(f.val2) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 7 AND f.flag_a = true AND jsonb_path_exists(f.items, ''$[*] ? (@.kind == \"alpha\")'')'
SELECT pg_temp.plan_uses_summary(:'q_rollup') AS rollup_plan_ok,
       pg_temp.same_rows(:'q_rollup') AS rollup_parity_ok;

\set q_month 'SELECT date_trunc(''month'', f.event_date) AS mo, count(*), sum(f.val1), sum((f.metrics->>''m03'')::float8) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 7 GROUP BY 1 ORDER BY 1'
SELECT pg_temp.plan_uses_summary(:'q_month') AS month_plan_ok,
       pg_temp.same_rows(:'q_month') AS month_parity_ok;

SELECT count(*) AS check_problems FROM sift.check('facts_dim_idx', heapallindexed => true);

RESET sift.test_limits;
RESET maintenance_work_mem;
RESET max_parallel_maintenance_workers;
RESET min_parallel_table_scan_size;
DROP TABLE facts, entity_groups;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
