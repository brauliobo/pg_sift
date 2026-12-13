-- High-cardinality GROUP BY spill combining cache: active hash table stays proportional to work_mem
-- instead of shrinking to a fixed 4K-slot cliff, reducing spill churn while staying within budget.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
SET hash_mem_multiplier = 1;

CREATE TABLE facts (
	id int NOT NULL,
	entity_id int NOT NULL,
	metric_i int NOT NULL,
	dim_code text NOT NULL
) WITH (autovacuum_enabled = false);

-- 240,000 rows over 60,000 distinct entities (clustered in 24K windows so a larger combining cache merges duplicates before spilling)
INSERT INTO facts
SELECT
	i,
	((i - 1) / 48000) * 12000 + (i % 12000),
	(i * 17) % 1000,
	'd_' || (i % 50)
-- 240K rows over 60K entities in 24K windows forces multiple work_mem spills to verify combining cache scaling
FROM generate_series(1, 240000) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, metric_i, dim_code);
VACUUM (FREEZE, ANALYZE) facts;

CREATE FUNCTION spill_stats(wm text, OUT spills bigint, OUT spill_bytes bigint, OUT peak_bytes bigint)
LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
BEGIN
	PERFORM set_config('work_mem', wm, true);
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' ||
			'SELECT entity_id, count(*), sum(metric_i), min(dim_code) FROM facts GROUP BY entity_id' INTO j;
	spills := coalesce(jsonb_path_query_first(j, '$.**."Spill Count"')::bigint, 0);
	spill_bytes := coalesce(jsonb_path_query_first(j, '$.**."Spill Bytes"')::bigint, 0);
	peak_bytes := coalesce(jsonb_path_query_first(j, '$.**."Peak Memory"')::bigint, 0);
END $$;

CREATE FUNCTION rows_md5(wm text, use_sift bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	r text;
BEGIN
	PERFORM set_config('work_mem', wm, true);
	PERFORM set_config('sift.enable_agg', CASE WHEN use_sift THEN 'on' ELSE 'off' END, true);
	EXECUTE 'SELECT md5(string_agg(x::text, '','' ORDER BY x::text)) FROM (' ||
			'SELECT entity_id, count(*) AS c, sum(metric_i) AS s, min(dim_code) AS m FROM facts GROUP BY entity_id) x' INTO r;
	RETURN r;
END $$;

-- 4MB work_mem keeps a substantially larger resident combining cache than 1MB (no 4K shrink cliff)
SELECT
	s1.spills > 0 AS small_spilled,
	s4.spills > 0 AS medium_spilled,
	s4.spills * 4 <= s1.spills AS fewer_spills_with_more_mem,
	s4.spill_bytes < s1.spill_bytes AS fewer_spill_bytes_with_more_mem,
	s1.peak_bytes <= 2 * 1024 * 1024 AS small_bounded,
	s4.peak_bytes <= 8 * 1024 * 1024 AS medium_bounded
FROM spill_stats('1MB') s1, spill_stats('4MB') s4;

-- Exact parity vs seqscan across spilling budgets and zero leftover temp files
SELECT
	rows_md5('512kB', true) = rows_md5('512kB', false) AS parity_512k,
	rows_md5('1MB', true) = rows_md5('1MB', false) AS parity_1m,
	rows_md5('4MB', true) = rows_md5('4MB', false) AS parity_4m,
	(SELECT count(*) FROM pg_ls_tmpdir()) = 0 AS no_temp_files;

-- Tight work_mem (spill_local_cap <= 2048): combining cache must accumulate groups instead of thrashing every batch
CREATE TABLE thrash (
	id int NOT NULL,
	grp int NOT NULL,
	v int NOT NULL,
	code text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO thrash
SELECT i, ((i - 1) / 24000) * 200 + (i % 200), i % 100, 'c_' || (i % 20)
-- 240K rows (~118 batches of 2048) distinguishes batch-level thrashing (~118 spills) from combining (< 25 spills)
FROM generate_series(1, 240000) i;

CREATE INDEX thrash_col ON thrash USING sift_col (id, grp, v, code);
VACUUM (FREEZE, ANALYZE) thrash;

DO $$
DECLARE
	kb int;
	j jsonb;
	spills bigint;
	got text;
	want text;
BEGIN
	FOREACH kb IN ARRAY ARRAY[255, 256] LOOP
		PERFORM set_config('work_mem', kb || 'kB', true);
		PERFORM set_config('sift.enable_agg', 'on', true);
		EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' ||
				'SELECT grp, count(*), sum(v), min(code) FROM thrash GROUP BY grp' INTO j;
		spills := coalesce(jsonb_path_query_first(j, '$.**."Spill Count"')::bigint, 0);
		-- 240,000 rows = ~118 batches of 2048; with cap <= 2048, thrashing spills ~110+ times, while combining cache spills < 25 times
		IF spills = 0 OR spills >= 25 THEN
			RAISE EXCEPTION 'expected bounded non-thrashing spills in (0, 25) at %kB, got %', kb, spills;
		END IF;
		EXECUTE 'SELECT md5(string_agg(x::text, '','' ORDER BY x::text)) FROM (SELECT grp, count(*), sum(v), min(code) FROM thrash GROUP BY grp) x' INTO got;
		PERFORM set_config('sift.enable_agg', 'off', true);
		EXECUTE 'SELECT md5(string_agg(x::text, '','' ORDER BY x::text)) FROM (SELECT grp, count(*), sum(v), min(code) FROM thrash GROUP BY grp) x' INTO want;
		IF got IS DISTINCT FROM want THEN
			RAISE EXCEPTION 'tight work_mem combining cache parity mismatch at %kB', kb;
		END IF;
	END LOOP;
END $$;

DROP FUNCTION spill_stats(text), rows_md5(text, bool);
DROP TABLE facts, thrash;
