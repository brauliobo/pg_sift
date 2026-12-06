-- Wave L-2 RAM/DSM/Hybrid/Parallel/Spill budget guards:
--   1. Sift Hybrid wide-row chunk memory <= 2.5 * work_mem
--   2. Parallel Phase-1 grouped + distinct + overflow_risk under tight work_mem
--   3. Grace / Two-Level / Distinct 4x skew spill under tight work_mem
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;

CREATE TABLE l2_hy (
	id int PRIMARY KEY,
	k1 int NOT NULL,
	k2 int NOT NULL,
	txt1 text NOT NULL,
	txt2 text NOT NULL,
	body text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO l2_hy
SELECT i,
	CASE WHEN i % 4 = 0 THEN 1 ELSE i % 500 END,
	i % 17,
	repeat('a', 400) || (i % 100),
	repeat('b', 400) || (i % 50),
	CASE WHEN i % 2 = 0 THEN 'matchword common' ELSE 'common' END
FROM generate_series(1, 3000) i;

CREATE INDEX l2_hy_text ON l2_hy USING sift (body);
CREATE INDEX l2_hy_col ON l2_hy USING sift_col (id, k1, k2, txt1, txt2);
VACUUM (FREEZE, ANALYZE) l2_hy;

CREATE FUNCTION hy_chunk_bytes() RETURNS bigint LANGUAGE sql VOLATILE AS
$$ SELECT coalesce(sum(total_bytes), 0)::bigint FROM pg_backend_memory_contexts WHERE name = 'sift hybrid chunk' $$;

-- 1. Hybrid wide chunk <= 2.5 * work_mem (128kB * 2.5 = 320kB)
SET work_mem = '128kB';
SET effective_cache_size = '8kB';
SELECT count(*) = 1500 AS hy_count,
	   max(cm) <= 128 * 1024 * 5 / 2 AS hy_peak_within_2_5x
FROM (
	SELECT id, k1, txt1, txt2, hy_chunk_bytes() AS cm
	FROM l2_hy
	WHERE body @@> 'matchword' AND k2 < 20
	OFFSET 0
) s;
SELECT sift_helpers.agg_check_outcome(
	'SELECT id, k1, length(txt1) AS len1, length(txt2) AS len2 FROM l2_hy WHERE body @@> ''matchword'' AND k2 < 20 ORDER BY id'
) AS hy_parity;

-- 2. Parallel Phase-1 grouped & distinct & overflow_risk under tight work_mem
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET sift.agg_force = on;
SET sift.test_agg_par_min_rows = 0;

SELECT sift_helpers.agg_check_outcome(
	'SELECT k1, count(*) AS c, count(DISTINCT k2) AS cd, sum(k2) AS s FROM l2_hy GROUP BY k1'
) AS par_grouped_distinct_parity;

-- Overflow check with LIMIT (cooperative overflow_risk check must still fire before emitting k=0)
CREATE TABLE l2_ovf (k int NOT NULL, v float8 NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO l2_ovf SELECT g % 10, CASE WHEN g IN (9, 19) THEN 1e308::float8 ELSE 1.0::float8 END FROM generate_series(1, 2000) g;
CREATE INDEX l2_ovf_col ON l2_ovf USING sift_col (k, v);
VACUUM (FREEZE, ANALYZE) l2_ovf;
\set VERBOSITY sqlstate
SELECT k, sum(v) AS sv FROM l2_ovf GROUP BY k ORDER BY k LIMIT 1;
\set VERBOSITY default

-- 3. Skewed GROUP BY & DISTINCT under tight work_mem = '64kB'
SET max_parallel_workers_per_gather = 0;
SET work_mem = '64kB';
SELECT sift_helpers.agg_check_outcome(
	'SELECT k1, count(*) AS c, sum(k2) AS s FROM l2_hy GROUP BY k1'
) AS skew_group_parity;
SELECT sift_helpers.agg_check_outcome(
	'SELECT k2, count(DISTINCT txt1) AS cd1, count(DISTINCT k1) AS cd2 FROM l2_hy GROUP BY k2'
) AS skew_distinct_parity;

RESET sift.test_agg_par_min_rows;
RESET sift.agg_force;
RESET min_parallel_table_scan_size;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
RESET max_parallel_workers_per_gather;
RESET effective_cache_size;
RESET work_mem;
DROP FUNCTION hy_chunk_bytes();
DROP TABLE l2_ovf, l2_hy;
DROP EXTENSION pg_sift_helpers, pg_sift_test, pg_sift;
