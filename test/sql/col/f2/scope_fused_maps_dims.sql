-- Regression test for fused scope summary builds with JSONB map measures,
-- non-BOOL dims (INT, plain TEXT, shredded TEXT, KEY_EXISTS, ARR_FLAGS),
-- 2D rollups, score bins, Top-K rings, DUAL_EXCL, and graceful fallback on
-- Phase 1 dict_overflow (col/f2/scope/build_fused.c, col/f2/build/p1_*.c).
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

-- 400 entities across 12 groups (contiguous entities per group, plus 20% cross-group overlap)
INSERT INTO entity_groups
SELECT e, 1 + ((e - 1) * 12) / 400 FROM generate_series(1, 400) e
UNION
SELECT e, 1 + ((e * 7) % 12) FROM generate_series(1, 400) e WHERE e % 5 = 0;

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	deleted_at timestamptz,
	kind_id int2 NOT NULL,
	code text NOT NULL,
	val1 float8 NOT NULL,
	val2 int NOT NULL,
	analysis jsonb NOT NULL,
	items jsonb NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false, parallel_workers = 2);

-- 32,000 rows spanning 12 groups x 6 months, ~3% soft-deleted (DUAL_EXCL),
-- INT/TEXT/shredded TEXT/KEY_EXISTS/ARR_FLAGS dims, and 6 JSONB map measures.
INSERT INTO facts
SELECT
	i,
	1 + ((i * 257) % 400),
	timestamptz '2024-01-01 00:00:00+00' + ((i % 180) * interval '1 day') + ((i % 86400) * interval '1 second'),
	CASE WHEN i % 33 = 0 THEN timestamptz '2024-12-31 00:00:00+00' ELSE NULL END,
	(i % 6)::int2,
	'c' || (i % 8),
	((i % 40) + 1) * 0.5,
	(i % 101) + 1,
	jsonb_build_object('tier', 't' || (i % 4)) ||
		CASE WHEN i % 2 = 0 THEN jsonb_build_object('opt', i) ELSE '{}'::jsonb END,
	CASE i % 5
		WHEN 0 THEN '[{"kind":"alpha"}]'::jsonb
		WHEN 1 THEN '[{"kind":"beta"}]'::jsonb
		WHEN 2 THEN '[{"kind":"alpha"},{"kind":"gamma"}]'::jsonb
		WHEN 3 THEN '[{"kind":"alpha"},{"kind":"beta"}]'::jsonb
		ELSE '[]'::jsonb
	END,
	jsonb_build_object('m00', ((i % 21) * 0.5))
		|| CASE WHEN i % 5 <> 0 THEN jsonb_build_object('m01', ((i % 17) * 0.5) + 1.0) ELSE '{}'::jsonb END
		|| CASE WHEN i % 2 = 0 THEN jsonb_build_object('m02', ((i % 19) + 1) * 0.25) ELSE '{}'::jsonb END
		|| CASE WHEN i % 3 = 0 THEN jsonb_build_object('m03', ((i % 13) + 1) * 0.25) ELSE '{}'::jsonb END
		|| CASE WHEN i % 5 = 0 THEN jsonb_build_object('m04', ((i % 11) + 1) * 0.25) ELSE '{}'::jsonb END
		|| CASE WHEN i % 7 = 0 THEN jsonb_build_object('m05', ((i % 7) + 1) * 0.25) ELSE '{}'::jsonb END
FROM generate_series(1, 32000) i;

VACUUM (FREEZE, ANALYZE) facts, entity_groups;

CREATE FUNCTION pg_temp.db_temp_bytes() RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE b bigint;
BEGIN
	PERFORM pg_stat_force_next_flush();
	PERFORM pg_stat_clear_snapshot();
	SELECT temp_bytes INTO b FROM pg_stat_database WHERE datname = current_database();
	RETURN b;
END $$;

CREATE FUNCTION pg_temp.info(idx regclass, what text) RETURNS bigint LANGUAGE sql AS $$
	SELECT (regexp_match(sift._test_f2_scope_info(idx, 0), what || '=([0-9]+)'))[1]::bigint
$$;

CREATE FUNCTION pg_temp.newest(idx regclass) RETURNS text LANGUAGE sql AS $$
	SELECT md5(string_agg(k || ':' || sift._test_f2_scope_latest(idx, 0, k, 32)::text, ',' ORDER BY k))
	FROM generate_series(1, 12) k
$$;

CREATE FUNCTION pg_temp.keys_md5(idx regclass) RETURNS text LANGUAGE sql AS $$
	SELECT md5(string_agg(scope_key || ':' || rows || ':' || coalesce(time_min::text, '') || ':' || coalesce(time_max::text, '') || ':' || sums::text, '|' ORDER BY scope_key))
	FROM sift._test_f2_scope_keys(idx, 0)
$$;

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
SET maintenance_work_mem = '8MB';
SET sift.test_limits = 'f2_granule_rows=256,rowbuf_rows=8000';

-- 1. Parallel CREATE INDEX: fused build handles map measures + bins + multi-dims + rollups + DUAL_EXCL
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT pg_temp.db_temp_bytes() AS t0 \gset
CREATE INDEX facts_fused_idx ON facts USING sift_col (
	id, entity_id, event_date, deleted_at,
	kind_id, code, val1, val2,
	analysis, items, metrics
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'analysis.tier text, analysis.opt int, items[]{kind text}, metrics.* float8',
	buckets = 'metrics.*: [4.0, 8.0]',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	track_changes = 'ctid'
);
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT pg_temp.db_temp_bytes() - :t0 AS fused_temp_bytes,
       (SELECT sum(bytes) FROM sift.parts('facts_fused_idx')) AS fused_parts_bytes,
       pg_temp.info('facts_fused_idx', 'parts') AS fused_parts,
       pg_temp.info('facts_fused_idx', 'fused') AS fused_cnt,
       pg_temp.info('facts_fused_idx', 'declined') AS declined_cnt,
       pg_temp.info('facts_fused_idx', 'reread_granules') AS reread_cnt \gset

SELECT :fused_parts >= 2 AS multi_part,
       :fused_cnt = 1 AS fused_ok,
       :declined_cnt = 0 AS declined_zero,
       :reread_cnt = 0 AS reread_zero,
       (('x' || lpad((regexp_match(sift._test_f2_scope_info('facts_fused_idx', 0), 'flags=([0-9a-f]+)'))[1], 8, '0'))::bit(32)::int & 16384) <> 0 AS dual_excl_active,
       :fused_temp_bytes <= :fused_parts_bytes * 3 + pg_temp.info('facts_fused_idx', 'bytes') * 2 AS temp_bounded_vs_parts;

SELECT sift._test_f2_scope_digest('facts_fused_idx', 0) AS fused_digest,
       pg_temp.newest('facts_fused_idx') AS fused_newest,
       pg_temp.keys_md5('facts_fused_idx') AS fused_keys \gset

-- Query parity across all-time, monthly, daily, dims, 2D rollups, map measures + bins, Top-K, live vs excluded
\set q_all_live 'SELECT count(*), sum(f.val1), sum(f.val2), sum((f.metrics->>''m00'')::float8), avg((f.metrics->>''m00'')::float8), min((f.metrics->>''m00'')::float8), max((f.metrics->>''m00'')::float8), count((f.metrics->>''m01'')::float8) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 5 AND f.deleted_at IS NULL'
\set q_all_unfilt 'SELECT count(*), sum(f.val1), sum(f.val2), sum((f.metrics->>''m00'')::float8) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 5'
\set q_month 'SELECT date_trunc(''month'', f.event_date) AS mo, count(*), sum(f.val1), sum((f.metrics->>''m00'')::float8) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 5 AND f.deleted_at IS NULL GROUP BY 1 ORDER BY 1'
\set q_day 'SELECT count(*), sum(f.val1), sum((f.metrics->>''m01'')::float8) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 5 AND f.deleted_at IS NULL AND f.event_date >= timestamptz ''2024-03-05 00:00:00+00'' AND f.event_date < timestamptz ''2024-03-20 00:00:00+00'''
\set q_dim_int 'SELECT f.kind_id, count(*), sum(f.val1), sum((f.metrics->>''m00'')::float8) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 5 AND f.deleted_at IS NULL GROUP BY 1 ORDER BY 1'
\set q_dim_txt 'SELECT f.code, count(*), sum(f.val2) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 5 AND f.deleted_at IS NULL GROUP BY 1 ORDER BY 1'
\set q_dim_jtxt 'SELECT f.analysis->>''tier'' AS tier, count(*), sum(f.val1) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 5 AND f.deleted_at IS NULL GROUP BY 1 ORDER BY 1'
\set q_dim_kex 'SELECT count(*), sum(f.val2) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 5 AND f.deleted_at IS NULL AND f.analysis ? ''opt'''
\set q_dim_arr 'SELECT count(*), sum(f.val1), sum((f.metrics->>''m00'')::float8) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 5 AND f.deleted_at IS NULL AND jsonb_path_exists(f.items, ''$[*] ? (@.kind == \"alpha\")'')'
\set q_rollup 'SELECT f.kind_id, count(*), sum(f.val1) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 5 AND f.deleted_at IS NULL AND jsonb_path_exists(f.items, ''$[*] ? (@.kind == \"alpha\")'') GROUP BY 1 ORDER BY 1'
\set q_bins 'SELECT count(*), count(*) FILTER (WHERE (f.metrics->>''m00'')::float8 >= 8.0), count(*) FILTER (WHERE (f.metrics->>''m00'')::float8 < 4.0), count(*) FILTER (WHERE (f.metrics->>''m00'')::float8 > 4.0 AND (f.metrics->>''m00'')::float8 < 8.0), count(*) FILTER (WHERE (f.metrics->>''m00'')::float8 = 4.0) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 5 AND f.deleted_at IS NULL'
\set q_topk 'SELECT f.id, f.event_date FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 5 AND f.deleted_at IS NULL ORDER BY f.event_date DESC, f.id DESC LIMIT 10'

SELECT
	pg_temp.plan_uses_summary(:'q_all_live') AND pg_temp.same_rows(:'q_all_live') AS all_live_ok,
	pg_temp.plan_uses_summary(:'q_all_unfilt') AND pg_temp.same_rows(:'q_all_unfilt') AS all_unfilt_ok,
	pg_temp.plan_uses_summary(:'q_month') AND pg_temp.same_rows(:'q_month') AS month_ok,
	pg_temp.plan_uses_summary(:'q_day') AND pg_temp.same_rows(:'q_day') AS day_ok,
	pg_temp.plan_uses_summary(:'q_dim_int') AND pg_temp.same_rows(:'q_dim_int') AS dim_int_ok,
	pg_temp.plan_uses_summary(:'q_dim_txt') AND pg_temp.same_rows(:'q_dim_txt') AS dim_txt_ok,
	pg_temp.plan_uses_summary(:'q_dim_jtxt') AND pg_temp.same_rows(:'q_dim_jtxt') AS dim_jtxt_ok,
	pg_temp.plan_uses_summary(:'q_dim_kex') AND pg_temp.same_rows(:'q_dim_kex') AS dim_kex_ok,
	pg_temp.plan_uses_summary(:'q_dim_arr') AND pg_temp.same_rows(:'q_dim_arr') AS dim_arr_ok,
	pg_temp.plan_uses_summary(:'q_rollup') AND pg_temp.same_rows(:'q_rollup') AS rollup_ok,
	pg_temp.plan_uses_summary(:'q_bins') AND pg_temp.same_rows(:'q_bins') AS bins_ok,
	pg_temp.same_rows(:'q_topk') AS topk_ok;

-- Compare fused summary bit-for-bit against unfused parallel rebuild & serial rebuild
SET maintenance_work_mem = '32MB';
SELECT sift._test_f2_scope_rebuild('facts_fused_idx') > 0 AS parallel_rebuild_workers;
SELECT sift._test_f2_scope_digest('facts_fused_idx', 0) = :'fused_digest' AS par_matches_fused,
       pg_temp.newest('facts_fused_idx') = :'fused_newest' AS par_rings_match,
       pg_temp.info('facts_fused_idx', 'reread_granules') > 0 AS rebuild_reread_gt0;

SET max_parallel_maintenance_workers = 0;
SELECT sift._test_f2_scope_rebuild('facts_fused_idx') = 0 AS serial_rebuild_ok;
SELECT sift._test_f2_scope_digest('facts_fused_idx', 0) = :'fused_digest' AS serial_matches_fused,
       (SELECT count(*) FROM sift.check('facts_fused_idx', heapallindexed => true)) AS check_problems;

SELECT pg_temp.info('facts_fused_idx', 'reread_granules') AS reread_before_cic,
       pg_temp.info('facts_fused_idx', 'fused') AS fused_before_cic,
       pg_temp.info('facts_fused_idx', 'declined') AS declined_before_cic \gset
DROP INDEX facts_fused_idx;

-- 2. Parallel CREATE INDEX CONCURRENTLY: fused prebuilt summary, zero reread, bit-for-bit parity
SET max_parallel_maintenance_workers = 2;
SET maintenance_work_mem = '8MB';
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT pg_temp.db_temp_bytes() AS t_cic \gset
CREATE INDEX CONCURRENTLY facts_cic_idx ON facts USING sift_col (
	id, entity_id, event_date, deleted_at,
	kind_id, code, val1, val2,
	analysis, items, metrics
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'analysis.tier text, analysis.opt int, items[]{kind text}, metrics.* float8',
	buckets = 'metrics.*: [4.0, 8.0]',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	track_changes = 'ctid'
);
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT pg_temp.db_temp_bytes() - :t_cic AS cic_temp_bytes,
       (SELECT sum(bytes) FROM sift.parts('facts_cic_idx')) AS cic_parts_bytes \gset
-- a concurrent build reads from the summary once the maintenance step seals its tracking (sift_f2_deletes_heard)
SELECT sift._test_f2_track_seal_step('facts_cic_idx', true, NULL) AS sealed;

SELECT pg_temp.info('facts_cic_idx', 'fused') = :fused_before_cic + 1 AS cic_fused_ok,
       pg_temp.info('facts_cic_idx', 'declined') = :declined_before_cic AS cic_declined_zero,
       pg_temp.info('facts_cic_idx', 'reread_granules') = :reread_before_cic AS cic_reread_zero,
       substring(sift._test_f2_scope_info('facts_cic_idx', 0) from 'prebuilt=[0-9/]+') AS cic_prebuilt,
       pg_temp.keys_md5('facts_cic_idx') = :'fused_keys' AS cic_keys_match,
       pg_temp.newest('facts_cic_idx') = :'fused_newest' AS cic_rings_match,
       pg_temp.plan_uses_summary(:'q_rollup') AND pg_temp.same_rows(:'q_rollup') AS cic_rollup_ok,
       pg_temp.plan_uses_summary(:'q_bins') AND pg_temp.same_rows(:'q_bins') AS cic_bins_ok,
       :cic_temp_bytes <= :cic_parts_bytes * 3 + pg_temp.info('facts_cic_idx', 'bytes') * 2 AS cic_temp_bounded,
       (SELECT count(*) FROM sift.check('facts_cic_idx', heapallindexed => true)) AS cic_check_problems;

SELECT pg_temp.info('facts_cic_idx', 'fused') AS fused_before_ovf,
       pg_temp.info('facts_cic_idx', 'declined') AS declined_before_ovf,
       pg_temp.info('facts_cic_idx', 'reread_granules') AS reread_before_ovf \gset
DROP INDEX facts_cic_idx;

-- 3. Graceful fallback: map-key column overflows Phase 1 bounded dict (dict_overflow) ->
--    cleanly declines (declined increments) and falls back to post-part build with identical results.
CREATE TABLE facts_ovf (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	val1 float8 NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false, parallel_workers = 2);

-- 20,000 rows with > 8192 distinct map keys (SIFT_P1_GLOBAL_DICT_CAP) -> Phase 1 dict_overflow
INSERT INTO facts_ovf
SELECT
	i,
	1 + ((i * 257) % 400),
	date '2024-01-01' + (i % 180),
	((i % 20) + 1) * 0.5,
	jsonb_build_object('k0', (i % 15) + 0.5, 'u' || i, 1.0, 'v' || (i % 300), 2.0)
FROM generate_series(1, 20000) i;

VACUUM (FREEZE, ANALYZE) facts_ovf;

SET maintenance_work_mem = '2MB';
SET sift.test_limits = 'f2_granule_rows=256,rowbuf_rows=3000,scope_pool_inline=65536';
CREATE INDEX facts_ovf_idx ON facts_ovf USING sift_col (
	id, entity_id, event_date, val1, metrics
) WITH (
	key_order = 'entity_id, id',
	paths = 'metrics.* float8',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	track_changes = 'ctid'
);

SELECT pg_temp.info('facts_ovf_idx', 'parts') >= 2 AS ovf_multi_part,
       pg_temp.info('facts_ovf_idx', 'fused') = :fused_before_ovf AS ovf_not_fused,
       pg_temp.info('facts_ovf_idx', 'declined') = :declined_before_ovf + 1 AS ovf_declined_ok,
       pg_temp.info('facts_ovf_idx', 'reread_granules') > :reread_before_ovf AS ovf_fallback_reread,
       pg_temp.same_rows('SELECT count(*), sum(f.val1), sum((f.metrics->>''k0'')::float8) FROM facts_ovf f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 5') AS ovf_parity_ok,
       (SELECT count(*) FROM sift.check('facts_ovf_idx', heapallindexed => true)) AS ovf_check_problems;

RESET sift.test_limits;
RESET maintenance_work_mem;
RESET max_parallel_maintenance_workers;
RESET min_parallel_table_scan_size;
DROP TABLE facts_ovf, facts, entity_groups;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
