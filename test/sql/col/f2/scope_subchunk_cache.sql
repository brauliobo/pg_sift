-- Track D regression: unified 64 KiB sub-chunk reader, per-sub-chunk hot_cache under small budget,
-- zero-cost open / plan-time EXPLAIN (no full-chunk unpack), batched sorted MEMBER_KEYS lookup,
-- lazy TOPK blocks (nkeys > 256), incremental refresh (BAS_BULKWRITE + 1-pass CRC), and sift.check parity.
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET TimeZone = 'UTC';
SET sift.test_create_format1 = off;

CREATE TABLE entity_groups (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);

-- 300 groups (> 256 so SEC_SCOPE_TOPK uses SIFT_SEC_TOPK_BLOCKS) and 1,500 entities (some multi-group)
INSERT INTO entity_groups
SELECT e, 1 + (e % 300) FROM generate_series(1, 1500) e;
INSERT INTO entity_groups
SELECT e, 1 + ((e + 17) % 300) FROM generate_series(1, 1500) e WHERE e % 5 = 0
ON CONFLICT DO NOTHING;

CREATE INDEX entity_groups_journal ON entity_groups USING sift_col (entity_id, group_id)
	WITH (track_changes = 'ctid');

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date timestamptz NOT NULL,
	dim_a int NOT NULL,
	metric_a int NOT NULL,
	metric_b int NOT NULL,
	excl_col int
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT
	i,
	1 + (i % 1500),
	timestamptz '2025-01-01 00:00:00+00' + (i % 360) * interval '1 day' + (i % 24) * interval '1 hour',
	i % 16,
	(i % 100) + 1,
	(i % 50) * 2,
	CASE WHEN i % 11 = 0 THEN 1 ELSE NULL END
FROM generate_series(1, 45000) i;

CREATE INDEX facts_col ON facts USING sift_col (entity_id, event_date, id, dim_a, metric_a, metric_b, excl_col)
	WITH (
		scope = 'group_id: entity_id -> entity_groups(entity_id, group_id)',
		track_changes = 'ctid'
	);

VACUUM (FREEZE, ANALYZE) facts, entity_groups;

-- Helper verifying bit-for-bit parity against stock PostgreSQL (sift.enable_agg = off)
CREATE FUNCTION check_parity(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE a text; b text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO b;
	RETURN a IS NOT DISTINCT FROM b;
END $$;

-- 1. Plan-time EXPLAIN must plan without opening/unpacking the scope chunk tree (0 index blocks read/hit on EXPLAIN)
CREATE FUNCTION explain_checks(q text, OUT has_sift bool, OUT explain_idx_blks bigint) LANGUAGE plpgsql AS $$
DECLARE l text; b0 bigint; b1 bigint;
BEGIN
	PERFORM pg_stat_clear_snapshot();
	SELECT coalesce(idx_blks_read, 0) + coalesce(idx_blks_hit, 0) INTO b0
	FROM pg_statio_user_indexes WHERE indexrelname = 'facts_col';
	has_sift := false;
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		has_sift := has_sift OR l LIKE '%Sift%';
	END LOOP;
	PERFORM pg_stat_clear_snapshot();
	SELECT coalesce(idx_blks_read, 0) + coalesce(idx_blks_hit, 0) INTO b1
	FROM pg_statio_user_indexes WHERE indexrelname = 'facts_col';
	explain_idx_blks := b1 - b0;
END $$;

-- Warm relcache/plan cache with a trivial explain, then measure EXPLAIN I/O for scope summary and scope-routed agg
SELECT (explain_checks('SELECT count(*) FROM facts')).has_sift AS warmup_sift;

SELECT
	(explain_checks('SELECT count(*), sum(metric_a), sum(metric_b) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 17')).*,
	(explain_checks('SELECT count(DISTINCT dim_a * 1000 + metric_a) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 17')).explain_idx_blks = 0 AS routed_explain_zero_io,
	(explain_checks('SELECT count(*), sum(metric_a) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = ANY(ARRAY[1, 17, 150, 299])')).has_sift AS plan_multi_key,
	(explain_checks('SELECT f.id, f.event_date FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 275 ORDER BY f.event_date DESC LIMIT 10')).has_sift AS plan_topk;

-- 2. Cold 1-key summary decompression ceiling (<= 512 KiB) & block reduction vs all-300-key query,
-- plus single-key & multi-key summary + lazy TOPK blocks (nkeys = 300 > 256) bit-for-bit parity.
CREATE FUNCTION cold_subchunk_checks(
	OUT one_key_stored bool,
	OUT one_key_decomp_le_512k bool,
	OUT all_keys_stored bool,
	OUT fewer_blks_than_all_keys bool,
	OUT less_decomp_than_all_keys bool)
LANGUAGE plpgsql AS $$
DECLARE
	p1 jsonb;
	p300 jsonb;
	d1 bigint;
	d300 bigint;
	b1 bigint;
	b300 bigint;
	arr300 int[];
BEGIN
	SELECT array_agg(k) INTO arr300 FROM generate_series(1, 300) k;
	PERFORM sift._test_f2_scope_pack_stats(true);
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, FORMAT JSON) '
		|| 'SELECT count(*), sum(metric_a), sum(metric_b) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 17'
		INTO p1;
	SELECT decompressed_bytes INTO d1 FROM sift._test_f2_scope_pack_stats(true);
	b1 := coalesce((p1->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
		+ coalesce((p1->0->'Plan'->>'Shared Read Blocks')::bigint, 0);

	SET LOCAL sift.backend_cache_kb = 0;
	EXECUTE format(
		'EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF, FORMAT JSON) '
		'SELECT g.group_id, count(*), sum(metric_a), sum(metric_b) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = ANY(%L::int[]) GROUP BY g.group_id',
		arr300)
		INTO p300;
	SELECT decompressed_bytes INTO d300 FROM sift._test_f2_scope_pack_stats(true);
	b300 := coalesce((p300->0->'Plan'->>'Shared Hit Blocks')::bigint, 0)
		+ coalesce((p300->0->'Plan'->>'Shared Read Blocks')::bigint, 0);

	one_key_stored := (jsonb_path_query_first(p1, '$.**."Scope Source"') #>> '{}') LIKE 'Stored%';
	one_key_decomp_le_512k := d1 > 0 AND d1 <= 512 * 1024;
	all_keys_stored := (jsonb_path_query_first(p300, '$.**."Scope Source"') #>> '{}') LIKE 'Stored%';
	fewer_blks_than_all_keys := b1 < b300;
	less_decomp_than_all_keys := d1 < d300;
END $$;

SELECT * FROM cold_subchunk_checks();

SELECT
	check_parity('SELECT count(*), sum(metric_a), sum(metric_b) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 17') AS single_key_parity,
	check_parity('SELECT g.group_id, count(*), sum(metric_a) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = ANY(ARRAY[1, 17, 150, 275, 300]) GROUP BY g.group_id') AS multi_key_parity,
	check_parity('SELECT dim_a, count(*), sum(metric_a) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 42 AND excl_col IS NULL GROUP BY dim_a') AS excl_dim_parity,
	check_parity('SELECT f.id, f.event_date FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 275 ORDER BY f.event_date DESC, f.id DESC LIMIT 10') AS topk_lazy_blocks_parity;

-- 3. Per-sub-chunk hot_cache under small 4 MB budget, tight 512 KB eviction pressure, and 0 KB (per-reader LRU fallback)
SET sift.backend_cache_kb = 4096;
SELECT bool_and(check_parity(format(
	'SELECT count(*), sum(metric_a) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = %s', k))) AS warm_4mb_60keys_parity
FROM generate_series(1, 60) k;

SET sift.backend_cache_kb = 512;
SELECT bool_and(check_parity(format(
	'SELECT count(*), sum(metric_b) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = %s', k))) AS pressure_512kb_parity
FROM generate_series(1, 120) k;
SELECT coalesce(sum(total_bytes), 0) <= 512 * 1024 * 5 / 2 AS pressure_512kb_cache_bounded
FROM pg_backend_memory_contexts
WHERE name LIKE 'sift cache%';

SET sift.backend_cache_kb = 0;
SELECT bool_and(check_parity(format(
	'SELECT count(*), sum(metric_a) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = %s', k))) AS nocache_lru_parity
FROM generate_series(1, 20) k;
RESET sift.backend_cache_kb;

-- 4. Batched sorted SEC_SCOPE_MEMBER_KEYS lookup: mix of missing/keyless, single-group, and multi-group entities
SELECT
	check_parity('SELECT entity_id, count(*), sum(metric_a) FROM facts WHERE entity_id IN (5, 10, 15, 42, 100, 500, 999, 1500, 999999) GROUP BY entity_id') AS batched_member_in_parity,
	check_parity('SELECT count(*), sum(metric_b) FROM facts WHERE entity_id = ANY(ARRAY[1500, 3, 5, 10, 25, 250, 750, 1250, -7, 888888])') AS batched_member_any_parity,
	check_parity('SELECT count(*) FROM facts WHERE entity_id IN (999991, 999992, 999993)') AS batched_member_all_missing_parity;

-- 5. Incremental refresh (BAS_BULKWRITE + 1-pass CRC) + sift.check(heapallindexed => true) == 0
INSERT INTO entity_groups VALUES (1501, 301), (1501, 17);
INSERT INTO facts
SELECT
	50000 + i,
	CASE WHEN i % 2 = 0 THEN 1501 ELSE 1 + (i % 50) END,
	timestamptz '2026-01-15 00:00:00+00' + i * interval '1 hour',
	i % 16,
	i,
	i * 3,
	NULL
FROM generate_series(1, 500) i;

VACUUM (ANALYZE) facts, entity_groups;

SELECT
	check_parity('SELECT count(*), sum(metric_a) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 17') AS post_refresh_existing_key,
	check_parity('SELECT count(*), sum(metric_a) FROM facts f JOIN entity_groups g ON g.entity_id = f.entity_id WHERE g.group_id = 301') AS post_refresh_new_key,
	check_parity('SELECT entity_id, count(*), sum(metric_a) FROM facts WHERE entity_id IN (1, 5, 17, 1501, 999999) GROUP BY entity_id') AS post_refresh_member_batch;

SELECT count(*) = 0 AS check_heapallindexed_clean
FROM sift.check('facts_col'::regclass, heapallindexed => true);

DROP FUNCTION check_parity(text), explain_checks(text), cold_subchunk_checks();
DROP TABLE facts, entity_groups;
DROP EXTENSION pg_sift_test, pg_sift;
