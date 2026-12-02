-- Fast Format-2 regression for parallel Top-N row scratch exhaustion (C5),
-- tight-work_mem thread clamping / arenas_fit (T4-5), bounded radix DSM pool (H11),
-- and sequential per-(worker, partition) radix spill readback (T3-13).
CREATE EXTENSION pg_sift;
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
	ok_plan := (NOT expect_threads OR threaded > 0) AND (NOT expect_gather OR has_gather);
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

SELECT 'radix_sql_spill_64kb' AS tag, * FROM check_par_case(
	'SELECT k1, count(*), sum(v), min(pad), max(pad), count(DISTINCT k2) FROM rdr_fact GROUP BY k1 ORDER BY k1',
	false, true);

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
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
