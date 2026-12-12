-- Fast Format-2 regression for parallel Top-N row scratch exhaustion (C5),
-- tight-work_mem thread clamping / arenas_fit (T4-5), bounded radix DSM pool (H11),
-- and sequential per-(worker, partition) radix spill readback (T3-13).
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers = 8;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=2048';
SET sift.agg_force = on;

CREATE TABLE rdr_fact (
	id int NOT NULL,
	ts timestamptz NOT NULL,
	dev int NOT NULL,
	k1 int NOT NULL,
	k2 int NOT NULL,
	v int NOT NULL,
	pad text NOT NULL
) WITH (autovacuum_enabled = false);

-- 40960 rows = 20 granules of 2048 (after 2 serial-head granules for Top-N: 18 >= SIFT_PAR_ITEMS_MIN = 16)
INSERT INTO rdr_fact
SELECT i,
       timestamptz '2024-01-01 00:00:00+00' + ((i * 37) % 14400) * interval '1 second',
       (i * 19) % 40,
       (i * 7919) % 2500,
       (i * 31) % 97,
       (i * 13) % 1000,
       lpad((i % 997)::text, 4, '0') || '-' || repeat(chr(97 + (i % 26)), 240)
FROM generate_series(1, 40960) AS i;

CREATE INDEX rdr_fact_col ON rdr_fact USING sift_col (id, ts, dev, k1, k2, v, pad);

CREATE TABLE rdr_dim (
	dev int PRIMARY KEY,
	grp int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO rdr_dim SELECT d, d % 7 FROM generate_series(0, 39) AS d;
VACUUM (FREEZE, ANALYZE) rdr_fact, rdr_dim;

CREATE FUNCTION check_par_case(q text, expect_threads bool, expect_gather bool)
RETURNS TABLE (ok_plan bool, same bool) LANGUAGE plpgsql AS $f$
DECLARE
	ln text;
	threaded int := 0;
	has_gather bool := false;
	got text;
	ref text;
	old_agg text := current_setting('sift.enable_agg');
	old_w text := current_setting('max_parallel_workers_per_gather');
BEGIN
	FOR ln IN EXECUTE 'EXPLAIN (ANALYZE, VERBOSE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		IF ln ~ 'Gather' THEN
			has_gather := true;
		END IF;
		IF ln ~ '\d+ folded by threads' THEN
			threaded := coalesce(substring(ln from '(\d+) folded by threads')::int, 0);
		END IF;
	END LOOP;
	EXECUTE 'SELECT md5(coalesce(string_agg(t::text, E''\n''), '''')) FROM (' || q || ') AS t' INTO got;
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	EXECUTE 'SELECT md5(coalesce(string_agg(t::text, E''\n''), '''')) FROM (' || q || ') AS t' INTO ref;
	PERFORM set_config('sift.enable_agg', old_agg, true);
	PERFORM set_config('max_parallel_workers_per_gather', old_w, true);
	ok_plan := (NOT expect_threads OR threaded > 0) AND
		CASE WHEN expect_gather IS NULL THEN NOT has_gather ELSE NOT expect_gather OR has_gather END;
	same := got IS NOT DISTINCT FROM ref;
	RETURN NEXT;
END $f$;

-- 1. T4-5 + C5: Top-N rows scales rows_sizes() at tight work_mem (16MB / 4 threads) and handles tight scratch safely
SET max_parallel_workers_per_gather = 3;
SET work_mem = '16MB';
SELECT 'topn_rows_int_16mb' AS tag, * FROM check_par_case(
	'SELECT id, k1, k2 FROM rdr_fact ORDER BY k1, k2, id LIMIT 15', false, false);
SELECT 'topn_rows_text_int_16mb' AS tag, * FROM check_par_case(
	'SELECT id, k1, length(pad) FROM rdr_fact ORDER BY pad COLLATE "C", k1, id LIMIT 15', false, false);
SET work_mem = '4MB';
SELECT 'topn_rows_text_int_4mb' AS tag, * FROM check_par_case(
	'SELECT id, k1, length(pad) FROM rdr_fact ORDER BY pad COLLATE "C", k1, id LIMIT 15', false, false);

-- 2. T4-5: Grouped agg clamps nthreads (8 -> 4) at 16MB work_mem instead of collapsing to 1 thread
SET max_parallel_workers_per_gather = 7;
SET work_mem = '16MB';
SELECT 'group_clamp_8_at_16mb' AS tag, * FROM check_par_case(
	'SELECT k2, count(*), sum(v) FROM rdr_fact GROUP BY k2 ORDER BY k2', true, false);

-- 3. T4-5: sift_agg_pin_wanted enforces arenas_fit (at 4MB work_mem, path.c must not block Gather for date_bin)
SET max_parallel_workers_per_gather = 3;
SET work_mem = '4MB';
SET parallel_setup_cost = 1;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET sift.test_agg_par_min_rows = 0;
SELECT 'tseries_4mb_allows_gather' AS tag, * FROM check_par_case(
	$$SELECT date_bin('1 hour', ts, timestamptz '2020-01-01') b, dev, count(*), sum(v) FROM rdr_fact GROUP BY 1, 2 ORDER BY 1, 2$$,
	false, true);

-- T4-5: Time-series & star join clamp nthreads at 64MB with 4/8 pool threads (exact parity)
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_table_scan_size;
RESET sift.test_agg_par_min_rows;
SET work_mem = '64MB';
SET max_parallel_workers_per_gather = 3;
SELECT 'tseries_64mb_4t' AS tag, * FROM check_par_case(
	$$SELECT date_bin('1 hour', ts, timestamptz '2020-01-01') b, dev, count(*), sum(v) FROM rdr_fact GROUP BY 1, 2 ORDER BY 1, 2$$,
	false, false);
SELECT 'star_64mb_4t' AS tag, * FROM check_par_case(
	'SELECT d.grp, count(*), sum(f.v) FROM rdr_fact f JOIN rdr_dim d ON d.dev = f.dev GROUP BY d.grp ORDER BY d.grp',
	false, false);

-- 4. T3-13 + H11: Sequential per-(worker, partition) radix spill parity + bounded DSM under high work_mem
SET work_mem = '64kB';
SET hash_mem_multiplier = 1;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET sift.test_agg_par_min_rows = 0;
SET max_parallel_workers_per_gather = 2;

DO $$
BEGIN
	IF NOT (SELECT ok_plan AND same FROM check_par_case(
		'SELECT k1, count(*), sum(v), min(pad), max(pad), count(DISTINCT k2) FROM rdr_fact GROUP BY k1 ORDER BY k1',
		false, NULL)) THEN
		RAISE EXCEPTION 'expected serial parity at 64 KiB';
	END IF;
END $$;
SET work_mem = '2MB';
SELECT 'radix_sql_spill_2mib' AS tag, * FROM check_par_case(
	'SELECT k1, count(*), sum(v), min(pad), max(pad), count(DISTINCT k2) FROM rdr_fact GROUP BY k1 ORDER BY k1',
	false, true);

SET work_mem = '64kB';
SELECT m AS mode, r.launched = 2 AS launched_all, r.bad AS wrong, r.spilled > 0 AS spilled
FROM (VALUES (0), (1), (2), (3)) AS v(m),
     LATERAL sift._test_radix_par(29, 2, 12, 4000, m, 64, 1) AS r
ORDER BY m;

-- High work_mem + hash_mem_multiplier: DSM pool stays bounded (<= 1024 chunks) and parity holds
SET work_mem = '512MB';
SET hash_mem_multiplier = 4;
SELECT r.launched = 2 AS launched_all, r.bad AS wrong, r.chunks <= 1024 AS bounded_chunks
FROM sift._test_radix_par(31, 2, 12, 4000, 0, 128, 0) AS r;

SELECT 'radix_sql_high_wm' AS tag, * FROM check_par_case(
	'SELECT k1, count(*), sum(v), count(DISTINCT k2), count(DISTINCT v) FROM rdr_fact GROUP BY k1 ORDER BY k1',
	false, true);

DROP FUNCTION check_par_case(text, bool, bool);
DROP TABLE rdr_fact, rdr_dim;

CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;
SET work_mem = '4MB';
RESET hash_mem_multiplier;
SET sift.test_limits = 'f2_granule_rows=1024';
SET max_parallel_maintenance_workers = 0;
\pset format unaligned

CREATE TABLE facts (id int PRIMARY KEY, part_key int NOT NULL, grp int NOT NULL, score int NOT NULL)
WITH (autovacuum_enabled = false);
CREATE INDEX facts_idx ON facts USING sift_col (id, part_key, grp, score)
WITH (key_order = 'part_key', track_changes = 'ctid', preagg = 'off');
SELECT sift._test_f2_split_many('facts_idx', 1, NULL, 11, 1000) AS splits;
INSERT INTO facts
SELECT p * 8192 + i, p * 1000 + 42, i % 5, CASE WHEN i = 1 THEN -1 ELSE (i * 1031) % 9193 END
FROM generate_series(0, 11) p, generate_series(1, 8192) i;
ANALYZE facts;
DELETE FROM facts WHERE id IN (SELECT p * 8192 + 1 FROM generate_series(0, 11) p);

SELECT count(*) AS partitions, count(*) FILTER (WHERE has_pending) AS parts_with_pending
FROM sift._test_f2_partitions('facts_idx');
SELECT count(DISTINCT part_id) AS parts_with_deletes FROM sift._test_f2_pending_dead('facts_idx');

SET min_parallel_index_scan_size = 0;
SET max_parallel_workers_per_gather = 1;
SET parallel_leader_participation = off;
\set grouped 'SELECT grp, count(*), sum(score), count(DISTINCT part_key) AS parts FROM facts GROUP BY grp ORDER BY grp'
SELECT plan LIKE '%Parallel Custom Scan (Sift Aggregate)%' AND plan LIKE '%Workers Launched: 1%' AS worker,
       sift_helpers.plan_granules_read(plan) AS granules
FROM (SELECT sift_helpers.plan_text(:'grouped', true) AS plan) p;
SELECT sift_helpers.agg_check(:'grouped') AS grouped_differences;

RESET parallel_leader_participation;
\set rescanned 'SELECT v.shift, (SELECT array_agg(id + v.shift ORDER BY score, id) FROM (SELECT id, score FROM facts ORDER BY score, id LIMIT 7) s) FROM (VALUES (0), (4), (7)) v(shift)'
SELECT plan LIKE '%Parallel Custom Scan (Sift Ordered Scan)%' AND plan LIKE '%Workers Launched: 1%' AS worker,
       plan ~ 'Limit .*loops=3' AS rescanned,
       sift_helpers.plan_granules_read(plan) BETWEEN 1 AND 95 AS stopped_early
FROM (SELECT sift_helpers.plan_text(:'rescanned', true) AS plan) p;
SELECT sift_helpers.agg_check(:'rescanned') AS rescan_differences;

DROP TABLE facts;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
