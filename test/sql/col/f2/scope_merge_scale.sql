-- Scale and growth-factor regression test for per-worker fused scope builders:
-- verifies O(nparticipants) fused sources (strictly < parts), bounded merge_peak_bytes,
-- bounded temp bytes, exact seqscan parity, bit-for-bit parity against serial &
-- parallel rebuilds, and sift.check cleanliness across CREATE INDEX and CIC.
\set ON_ERROR_STOP on
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
-- small tables that still split into several key ranges in a parallel build
SET sift.test_limits = 'par_range_granules=1';
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);

-- 1,000 entities across 100 groups (10 primary entities per group + 20% cross-group overlap)
INSERT INTO entity_groups
SELECT e, 1 + ((e - 1) * 100) / 1000 FROM generate_series(1, 1000) e
UNION
SELECT e, 1 + (((e - 1) * 100) / 1000 + 1) % 100 FROM generate_series(1, 1000) e WHERE e % 5 = 0;

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	deleted_at timestamptz,
	kind_id int2 NOT NULL,
	val1 float8 NOT NULL,
	note text NOT NULL,
	items jsonb NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false, parallel_workers = 2);

-- 64,000 rows spanning 100 groups across 48 months daily, ~3% soft-deleted (DUAL_EXCL),
-- low-card dims + 2D rollup, and 12 JSONB map measures.
\set scale_rows 64000
INSERT INTO facts
SELECT
	i,
	1 + ((i * 521) % 1000),
	timestamptz '2021-01-01 00:00:00+00'
		+ ((((((i * 521) % 1000) / 10) * 48) / 100) * 30 + (i % 45)) * interval '1 day'
		+ ((i % 86400) * interval '1 second'),
	CASE WHEN i % 33 = 0 THEN timestamptz '2025-12-31 00:00:00+00' ELSE NULL END,
	(i % 3)::int2,
	((i % 40) + 1) * 0.5,
	md5(i::text) || md5((i * 7)::text),
	CASE i % 3
		WHEN 0 THEN '[{"kind":"alpha"}]'::jsonb
		WHEN 1 THEN '[{"kind":"beta"}]'::jsonb
		ELSE '[]'::jsonb
	END,
	jsonb_build_object(
		'm00', ((i % 21) * 0.5),
		'm01', ((i % 17) * 0.5) + 1.0,
		'm02', ((i % 19) + 1) * 0.25,
		'm03', ((i % 13) + 1) * 0.25,
		'm04', ((i % 11) + 1) * 0.25,
		'm05', ((i % 7) + 1) * 0.25,
		'm06', ((i % 23) + 1) * 0.25,
		'm07', ((i % 29) + 1) * 0.25,
		'm08', ((i % 31) + 1) * 0.25,
		'm09', ((i % 37) + 1) * 0.25,
		'm10', ((i % 41) + 1) * 0.25,
		'm11', ((i % 43) + 1) * 0.25
	)
FROM generate_series(1, :scale_rows) i; -- 64k rows spans >= 6 parallel parts x 100 groups x 48 months at 16MB maintenance_work_mem to exercise per-worker fused scope builders and merge bounds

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
	FROM generate_series(1, 100) k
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
SET maintenance_work_mem = '16MB';

-- 1. Parallel CREATE INDEX: >= 6 parts, 48 months, fused_sources <= nparticipants (< parts),
--    bounded merge_peak_bytes (<= 2 * maintenance_work_mem) & temp (<= 3x parts + 2x the summary, which a build held to its budget writes as runs)
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT pg_temp.db_temp_bytes() AS t0 \gset
CREATE INDEX facts_scale_idx ON facts USING sift_col (
	id, entity_id, event_date, deleted_at,
	kind_id, val1, note, items, metrics
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'items[]{kind text}, metrics.* float8',
	buckets = 'metrics.*: [4.0, 8.0]',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	track_changes = 'ctid'
);
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT pg_temp.db_temp_bytes() - :t0 AS build_temp_bytes,
       (SELECT sum(bytes) FROM sift.parts('facts_scale_idx')) AS parts_bytes,
       pg_temp.info('facts_scale_idx', 'parts') AS nparts,
       pg_temp.info('facts_scale_idx', 'fused') AS fused_cnt,
       pg_temp.info('facts_scale_idx', 'declined') AS declined_cnt,
       pg_temp.info('facts_scale_idx', 'reread_granules') AS reread_cnt,
       pg_temp.info('facts_scale_idx', 'fused_sources') AS fused_srcs,
       pg_temp.info('facts_scale_idx', 'merge_peak_bytes') AS merge_peak,
       (SELECT fused_sources FROM sift._test_f2_scope_build_stats(false)) AS stats_srcs,
       (SELECT merge_peak_bytes FROM sift._test_f2_scope_build_stats(false)) AS stats_peak \gset

SELECT :nparts >= 6 AS parts_ge_6,
       (SELECT count(DISTINCT date_trunc('month', event_date)) FROM facts) >= 48 AS months_ge_48,
       :fused_cnt >= 1 AS fused_ok,
       :declined_cnt = 0 AS declined_zero,
       :reread_cnt = 0 AS reread_zero,
       :fused_srcs >= 1 AND :fused_srcs <= 3 AND :fused_srcs < :nparts AS fused_sources_per_worker,
       :stats_srcs = :fused_srcs AS stats_sources_match,
       :merge_peak > 0 AND :merge_peak <= 2 * 16 * 1024 * 1024 AS merge_peak_bounded,
       :stats_peak = :merge_peak AS stats_peak_match,
       (('x' || lpad((regexp_match(sift._test_f2_scope_info('facts_scale_idx', 0), 'flags=([0-9a-f]+)'))[1], 8, '0'))::bit(32)::int & 16384) <> 0 AS dual_excl_active,
       :build_temp_bytes <= :parts_bytes * 3 + pg_temp.info('facts_scale_idx', 'bytes') * 2 AS temp_bounded_vs_parts;

SELECT pg_temp.newest('facts_scale_idx') AS fused_newest,
       pg_temp.keys_md5('facts_scale_idx') AS fused_keys \gset

-- Query parity across all-time, monthly, daily, dim GROUP BY, 2D rollup GROUP BY, map aggs, Top-K rings, live vs excluded
\set q_all_live 'SELECT count(*), sum(f.val1), sum((f.metrics->>''m00'')::float8), avg((f.metrics->>''m05'')::float8), min((f.metrics->>''m11'')::float8), max((f.metrics->>''m11'')::float8), count((f.metrics->>''m09'')::float8) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 42 AND f.deleted_at IS NULL'
\set q_all_unfilt 'SELECT count(*), sum(f.val1), sum((f.metrics->>''m00'')::float8), sum((f.metrics->>''m11'')::float8) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 42'
\set q_month 'SELECT date_trunc(''month'', f.event_date) AS mo, count(*), sum(f.val1), sum((f.metrics->>''m00'')::float8) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 42 AND f.deleted_at IS NULL GROUP BY 1 ORDER BY 1'
\set q_day 'SELECT count(*), sum(f.val1), sum((f.metrics->>''m03'')::float8) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 42 AND f.deleted_at IS NULL AND f.event_date >= timestamptz ''2022-08-01 00:00:00+00'' AND f.event_date < timestamptz ''2022-08-20 00:00:00+00'''
\set q_dim_int 'SELECT f.kind_id, count(*), sum(f.val1), sum((f.metrics->>''m02'')::float8) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 42 AND f.deleted_at IS NULL GROUP BY 1 ORDER BY 1'
\set q_dim_arr 'SELECT count(*), sum(f.val1), sum((f.metrics->>''m00'')::float8) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 42 AND f.deleted_at IS NULL AND jsonb_path_exists(f.items, ''$[*] ? (@.kind == \"alpha\")'')'
\set q_rollup 'SELECT f.kind_id, count(*), sum(f.val1) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 42 AND f.deleted_at IS NULL AND jsonb_path_exists(f.items, ''$[*] ? (@.kind == \"alpha\")'') GROUP BY 1 ORDER BY 1'
\set q_bins 'SELECT count(*), count(*) FILTER (WHERE (f.metrics->>''m00'')::float8 >= 8.0), count(*) FILTER (WHERE (f.metrics->>''m00'')::float8 < 4.0) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 42 AND f.deleted_at IS NULL'
\set q_topk 'SELECT f.id, f.event_date FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 42 AND f.deleted_at IS NULL ORDER BY f.event_date DESC, f.id DESC LIMIT 10'

SELECT
	pg_temp.plan_uses_summary(:'q_all_live') AND pg_temp.same_rows(:'q_all_live') AS all_live_ok,
	pg_temp.plan_uses_summary(:'q_all_unfilt') AND pg_temp.same_rows(:'q_all_unfilt') AS all_unfilt_ok,
	pg_temp.plan_uses_summary(:'q_month') AND pg_temp.same_rows(:'q_month') AS month_ok,
	pg_temp.plan_uses_summary(:'q_day') AND pg_temp.same_rows(:'q_day') AS day_ok,
	pg_temp.plan_uses_summary(:'q_dim_int') AND pg_temp.same_rows(:'q_dim_int') AS dim_int_ok,
	pg_temp.plan_uses_summary(:'q_dim_arr') AND pg_temp.same_rows(:'q_dim_arr') AS dim_arr_ok,
	pg_temp.plan_uses_summary(:'q_rollup') AND pg_temp.same_rows(:'q_rollup') AS rollup_ok,
	pg_temp.plan_uses_summary(:'q_bins') AND pg_temp.same_rows(:'q_bins') AS bins_ok,
	pg_temp.same_rows(:'q_topk') AS topk_ok;

-- Parity against parallel and serial post-part rebuilds + sift.check
SET maintenance_work_mem = '32MB';
SELECT sift._test_f2_scope_rebuild('facts_scale_idx') > 0 AS parallel_rebuild_workers;
SELECT pg_temp.keys_md5('facts_scale_idx') = :'fused_keys' AS par_keys_match,
       pg_temp.newest('facts_scale_idx') = :'fused_newest' AS par_rings_match,
       pg_temp.info('facts_scale_idx', 'merge_peak_bytes') > 0 AS par_merge_peak_gt0;

SET max_parallel_maintenance_workers = 0;
SELECT sift._test_f2_scope_rebuild('facts_scale_idx') = 0 AS serial_rebuild_ok;
SELECT pg_temp.keys_md5('facts_scale_idx') = :'fused_keys' AS serial_keys_match,
       pg_temp.newest('facts_scale_idx') = :'fused_newest' AS serial_rings_match,
       (SELECT count(*) FROM sift.check('facts_scale_idx', heapallindexed => true)) AS check_problems;

SELECT pg_temp.info('facts_scale_idx', 'reread_granules') AS reread_before_cic,
       pg_temp.info('facts_scale_idx', 'fused') AS fused_before_cic,
       pg_temp.info('facts_scale_idx', 'declined') AS declined_before_cic \gset
DROP INDEX facts_scale_idx;

-- 2. Parallel CREATE INDEX CONCURRENTLY: same invariants (per-worker fused_sources, bounded merge_peak_bytes & temp)
SET max_parallel_maintenance_workers = 2;
SET maintenance_work_mem = '16MB';
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT pg_temp.db_temp_bytes() AS t_cic \gset
CREATE INDEX CONCURRENTLY facts_scale_cic_idx ON facts USING sift_col (
	id, entity_id, event_date, deleted_at,
	kind_id, val1, note, items, metrics
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'items[]{kind text}, metrics.* float8',
	buckets = 'metrics.*: [4.0, 8.0]',
	scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
	track_changes = 'ctid'
);
SELECT pg_stat_force_next_flush() \g /dev/null
SELECT pg_temp.db_temp_bytes() - :t_cic AS cic_temp_bytes,
       (SELECT sum(bytes) FROM sift.parts('facts_scale_cic_idx')) AS cic_parts_bytes,
       pg_temp.info('facts_scale_cic_idx', 'parts') AS cic_nparts,
       pg_temp.info('facts_scale_cic_idx', 'fused_sources') AS cic_srcs,
       pg_temp.info('facts_scale_cic_idx', 'merge_peak_bytes') AS cic_peak \gset
-- a concurrent build reads from the summary once the maintenance step seals its tracking (sift_f2_deletes_heard)
SELECT sift._test_f2_track_seal_step('facts_scale_cic_idx', true, NULL) AS sealed;

SELECT :cic_nparts >= 6 AS cic_parts_ge_6,
       pg_temp.info('facts_scale_cic_idx', 'fused') = :fused_before_cic + 1 AS cic_fused_ok,
       pg_temp.info('facts_scale_cic_idx', 'declined') = :declined_before_cic AS cic_declined_zero,
       pg_temp.info('facts_scale_cic_idx', 'reread_granules') = :reread_before_cic AS cic_reread_zero,
       :cic_srcs >= 1 AND :cic_srcs <= 3 AND :cic_srcs < :cic_nparts AS cic_sources_per_worker,
       :cic_peak > 0 AND :cic_peak <= 2 * 16 * 1024 * 1024 AS cic_peak_bounded,
       substring(sift._test_f2_scope_info('facts_scale_cic_idx', 0) from 'prebuilt=[0-9/]+') AS cic_prebuilt,
       pg_temp.keys_md5('facts_scale_cic_idx') = :'fused_keys' AS cic_keys_match,
       pg_temp.newest('facts_scale_cic_idx') = :'fused_newest' AS cic_rings_match,
       pg_temp.plan_uses_summary(:'q_rollup') AND pg_temp.same_rows(:'q_rollup') AS cic_rollup_ok,
       :cic_temp_bytes <= :cic_parts_bytes * 3 + pg_temp.info('facts_scale_cic_idx', 'bytes') * 2 AS cic_temp_bounded,
       (SELECT count(*) FROM sift.check('facts_scale_cic_idx', heapallindexed => true)) AS cic_check_problems;

SELECT pg_temp.info('facts_scale_cic_idx', 'fused') AS fused_before_scale,
       pg_temp.info('facts_scale_cic_idx', 'declined') AS declined_before_scale,
       pg_temp.info('facts_scale_cic_idx', 'reread_granules') AS reread_before_scale \gset
DROP INDEX facts_scale_cic_idx;

-- 3. 2-point scale-law assertion (N = 64 keys vs 4N = 256 keys, DUAL_EXCL + multi-dim + 12 map measures):
--    proves O(1 key) streaming merge memory (merge_peak_4N <= 1.5 * merge_peak_N) and bounded
--    worker stage temp (128 bytes per input row) under forced parallel spill.
--    The temp budget is independent of the finished parts' worker-trained compression.
CREATE TABLE entity_groups_64 (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
INSERT INTO entity_groups_64
SELECT e, 1 + ((e - 1) * 64) / 1000 FROM generate_series(1, 1000) e
UNION
SELECT e, 1 + (((e - 1) * 64) / 1000 + 1) % 64 FROM generate_series(1, 1000) e WHERE e % 5 = 0;

CREATE TABLE entity_groups_256 (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);
INSERT INTO entity_groups_256
SELECT e, 1 + ((e - 1) * 256) / 1000 FROM generate_series(1, 1000) e
UNION
SELECT e, 1 + (((e - 1) * 256) / 1000 + 1) % 256 FROM generate_series(1, 1000) e WHERE e % 5 = 0;
VACUUM (FREEZE, ANALYZE) entity_groups_64, entity_groups_256;

SET max_parallel_maintenance_workers = 2;
SET min_parallel_table_scan_size = 0;
SET maintenance_work_mem = '4MB';

CREATE INDEX facts_scale_n64_idx ON facts USING sift_col (
	id, entity_id, event_date, deleted_at,
	kind_id, val1, note, items, metrics
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'items[]{kind text}, metrics.* float8',
	buckets = 'metrics.*: [4.0, 8.0]',
	scope = 'group_id: entity_id -> entity_groups_64(entity_id, group_id)',
	track_changes = 'ctid'
);
SELECT pg_temp.info('facts_scale_n64_idx', 'keys') AS keys_n,
       pg_temp.info('facts_scale_n64_idx', 'fused') AS fused_n,
       pg_temp.info('facts_scale_n64_idx', 'declined') AS declined_n,
       pg_temp.info('facts_scale_n64_idx', 'reread_granules') AS reread_n,
       pg_temp.info('facts_scale_n64_idx', 'merge_peak_bytes') AS peak_n,
       (('x' || lpad((regexp_match(sift._test_f2_scope_info('facts_scale_n64_idx', 0), 'flags=([0-9a-f]+)'))[1], 8, '0'))::bit(32)::int & 16384) <> 0 AS dual_excl_n,
       ambuild_temp_bytes AS stage_temp_n
FROM sift._test_build_stats() \gset
DROP INDEX facts_scale_n64_idx;

CREATE INDEX facts_scale_n256_idx ON facts USING sift_col (
	id, entity_id, event_date, deleted_at,
	kind_id, val1, note, items, metrics
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'items[]{kind text}, metrics.* float8',
	buckets = 'metrics.*: [4.0, 8.0]',
	scope = 'group_id: entity_id -> entity_groups_256(entity_id, group_id)',
	track_changes = 'ctid'
);
SELECT pg_temp.info('facts_scale_n256_idx', 'keys') AS keys_4n,
       pg_temp.info('facts_scale_n256_idx', 'fused') AS fused_4n,
       pg_temp.info('facts_scale_n256_idx', 'declined') AS declined_4n,
       pg_temp.info('facts_scale_n256_idx', 'reread_granules') AS reread_4n,
       pg_temp.info('facts_scale_n256_idx', 'merge_peak_bytes') AS peak_4n,
       (('x' || lpad((regexp_match(sift._test_f2_scope_info('facts_scale_n256_idx', 0), 'flags=([0-9a-f]+)'))[1], 8, '0'))::bit(32)::int & 16384) <> 0 AS dual_excl_4n,
       ambuild_temp_bytes AS stage_temp_4n
FROM sift._test_build_stats() \gset

\set q_scale_4n 'SELECT f.kind_id, count(*), sum(f.val1), sum((f.metrics->>''m00'')::float8) FROM facts f JOIN entity_groups_256 g ON g.entity_id = f.entity_id WHERE g.group_id = 42 AND f.deleted_at IS NULL GROUP BY 1 ORDER BY 1'
\pset format unaligned
SELECT :keys_n = 64 AND :keys_4n = 256 AS keys_4x,
       :'dual_excl_n'::bool AND :'dual_excl_4n'::bool AS scale_dual_excl_active,
       :fused_n = :fused_before_scale + 1 AND :fused_4n = :fused_n + 1 AS scale_fused_both,
       :declined_n = :declined_before_scale AND :declined_4n = :declined_before_scale AS scale_declined_zero,
       :reread_n = :reread_before_scale AND :reread_4n = :reread_before_scale AS scale_reread_zero,
       :peak_n > 0 AND :peak_4n > 0 AND :peak_4n * 10 <= :peak_n * 15 AS merge_peak_4n_le_1_5x,
       :stage_temp_n BETWEEN 1 AND :scale_rows * 128 AS stage_temp_n_bounded,
       :stage_temp_4n BETWEEN 1 AND :scale_rows * 128 AS stage_temp_4n_bounded,
       pg_temp.plan_uses_summary(:'q_scale_4n') AND pg_temp.same_rows(:'q_scale_4n') AS scale_4n_parity;

DROP INDEX facts_scale_n256_idx;
DROP TABLE entity_groups_64, entity_groups_256;
RESET maintenance_work_mem;
RESET max_parallel_maintenance_workers;
RESET min_parallel_table_scan_size;
DROP TABLE facts, entity_groups;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
