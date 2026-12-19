-- Fast Format 2.1 + Format 2.0 regression test for streaming SEC_SKIP_INDEX
-- serialization when early skip streams (INT_BITSET64 / EXACT_SET) stop before
-- w->gcap grows past initial capacity (>256 granules per streamed part).
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.agg_force = on;
\set VERBOSITY terse

CREATE TABLE facts (
	id int NOT NULL,
	entity_id int,
	metric int,
	tag text
) WITH (autovacuum_enabled = false);

-- 40,000 scrambled rows -> ranged streaming build (~20,000 rows/part >= SIFT_AUX_SKIP_MIN_ROWS);
-- at f2_granule_rows=128, this yields >312 granules (>256 total, ~157 per streamed part,
-- growing w->gcap 64 -> 128 -> 256).
-- Within each 20,000-row key range (pos = id % 20000):
--   pos < 5120      (granules 0..39, < 64):
--     entity_id in {100,102,104,106,108,110} -> INT_BITSET64 (odd 105 inside zone!)
--     metric    in {0,1000,2000,3000,4000,5000} -> EXACT_SET (2500 inside zone!)
--     tag       in 4 short tags -> low-cardinality exact/dict skip
--   pos 5120..10239 (granules 40..79):
--     entity_id switches to wide-span EXACT_SET (INT_BITSET64 stops at gcap=64)
--     metric switches to high-cardinality ints (EXACT_SET stops at gcap=64)
--     tag switches to high-entropy text (drives spill + ample skip budget)
--   pos >= 10240    (granules 80..156):
--     entity_id and metric are NULL; tag stays high-entropy text.
INSERT INTO facts
SELECT
	id,
	CASE
		WHEN (id % 20000) < 5120 THEN 100 + ((id % 20000) % 6) * 2
		WHEN (id % 20000) < 10240 THEN ((id % 20000) % 5) * 2000
		ELSE NULL
	END AS entity_id,
	CASE
		WHEN (id % 20000) < 5120 THEN ((id % 20000) % 6) * 1000
		WHEN (id % 20000) < 10240 THEN 100000 + ((id % 20000) % 2048)
		ELSE NULL
	END AS metric,
	CASE
		WHEN (id % 20000) < 5120 THEN 't_' || ((id % 20000) % 4)
		ELSE 'hi_' || md5(id::text) || md5((id + 50000)::text) || md5((id + 100000)::text) || md5((id + 150000)::text)
			|| md5((id + 200000)::text) || md5((id + 250000)::text) || md5((id + 300000)::text) || md5((id + 350000)::text)
	END AS tag
FROM (
	SELECT ((g * 7919) % 40000) AS id
	FROM generate_series(0, 39999) g
) s;

VACUUM (FREEZE, ANALYZE) facts;

CREATE FUNCTION pg_temp.skip_pruned(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	n bigint;
BEGIN
	SET LOCAL enable_seqscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.enable_col_scan = on;
	EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
	SELECT coalesce((elem -> 'Sift' -> 'Granules' ->> 'Pruned By Skip Index')::bigint, 0)
	INTO n
	FROM jsonb_path_query(j, '$.** ? (exists(@."Sift"."Granules"."Pruned By Skip Index"))') elem
	LIMIT 1;
	RETURN coalesce(n, 0);
END $$;

CREATE FUNCTION pg_temp.parity_diff(where_sql text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
	d bigint;
BEGIN
	SET LOCAL enable_seqscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL sift.enable_col_scan = on;
	EXECUTE 'CREATE TEMP TABLE _sift_rows ON COMMIT DROP AS SELECT id, entity_id, metric FROM facts WHERE ' || where_sql;
	SET LOCAL enable_seqscan = on;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL sift.enable_col_scan = off;
	EXECUTE 'CREATE TEMP TABLE _seq_rows ON COMMIT DROP AS SELECT id, entity_id, metric FROM facts WHERE ' || where_sql;
	SELECT count(*) INTO d FROM (
		(SELECT * FROM _sift_rows EXCEPT ALL SELECT * FROM _seq_rows)
		UNION ALL
		(SELECT * FROM _seq_rows EXCEPT ALL SELECT * FROM _sift_rows)
	) diff;
	DROP TABLE _sift_rows;
	DROP TABLE _seq_rows;
	RETURN d;
END $$;

CREATE FUNCTION pg_temp.run_stream_skip_case(fmt text) RETURNS TABLE (
	format_ver text,
	streamed boolean,
	gt_256_grans boolean,
	has_skip boolean,
	first_q_cnt bigint,
	quar_cnt bigint,
	pruned_bitset boolean,
	pruned_exact boolean,
	diff_hit_early bigint,
	diff_hit_mid bigint,
	diff_miss_bitset bigint,
	diff_miss_exact bigint,
	check_issues bigint
) LANGUAGE plpgsql AS $$
DECLARE
	v_partitions int;
	v_parts int;
	v_spilled bigint;
	v_grans int;
	v_has_skip boolean;
	v_first bigint;
	v_quar bigint;
	v_p_bs bigint;
	v_p_ex bigint;
	v_d1 bigint;
	v_d2 bigint;
	v_d3 bigint;
	v_d4 bigint;
	v_chk bigint;
BEGIN
	EXECUTE format('SET LOCAL sift.format_version = %L', fmt);
	SET LOCAL sift.test_limits = 'f2_granule_rows=128';
	SET LOCAL maintenance_work_mem = '4MB';
	CREATE INDEX facts_stream_skip_idx ON facts USING sift_col (id, entity_id, metric, tag) WITH (key_order = 'id');

	SELECT partitions, parts_written, spilled_slices INTO v_partitions, v_parts, v_spilled FROM sift._test_build_stats();
	SELECT (regexp_match(sift._test_f2_check_keys('facts_stream_skip_idx'), 'granules=([0-9]+)'))[1]::int INTO v_grans;
	SELECT EXISTS (SELECT 1 FROM sift.index_choices('facts_stream_skip_idx') WHERE choice = 'skip_index') INTO v_has_skip;

	SET LOCAL enable_seqscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL sift.enable_col_scan = on;
	SELECT count(*) INTO v_first FROM facts WHERE entity_id = 104;
	SELECT count(*) INTO v_quar FROM sift.quarantine;

	v_p_bs := pg_temp.skip_pruned('SELECT count(*) FROM facts WHERE entity_id = 105');
	v_p_ex := pg_temp.skip_pruned('SELECT count(*) FROM facts WHERE metric = 2500');

	v_d1 := pg_temp.parity_diff('entity_id = 104');
	v_d2 := pg_temp.parity_diff('entity_id = 4000');
	v_d3 := pg_temp.parity_diff('entity_id = 105');
	v_d4 := pg_temp.parity_diff('metric = 2500');

	SELECT count(*) INTO v_chk FROM sift.check('facts_stream_skip_idx'::regclass, true);
	DROP INDEX facts_stream_skip_idx;

	RETURN QUERY SELECT
		fmt,
		(v_partitions >= 2 AND v_parts >= 2 AND v_spilled > 0),
		(v_grans > 256),
		v_has_skip,
		v_first,
		v_quar,
		(v_p_bs > 0),
		(v_p_ex > 0),
		v_d1,
		v_d2,
		v_d3,
		v_d4,
		v_chk;
END $$;

SELECT * FROM pg_temp.run_stream_skip_case('2.1');
SELECT * FROM pg_temp.run_stream_skip_case('2.0');

DROP TABLE facts;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
