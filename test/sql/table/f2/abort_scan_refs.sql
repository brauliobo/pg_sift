-- A statement that fails in the middle of a scan of a sift_table gives back the granules its scan and its slot held: the error deletes the memory of the scan without ending
-- it, and the resource owner of the statement releases what it kept, so the point cache can still drop every granule (here under a budget of 1 kB). Run with Format 2.0 tables.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
\set VERBOSITY terse
CREATE TABLE asr (id int, k int, t text) USING sift_table;
INSERT INTO asr SELECT g, g % 7, 'row ' || g FROM generate_series(1, 50000) g;
CREATE INDEX asr_k ON asr (k);
VACUUM ANALYZE asr;
\c -
SET enable_seqscan = off;
SET enable_indexscan = off;
SET sift.enable_agg = off;
SELECT count(t) FROM asr WHERE k = 3 AND 1 / (id - 25000) <> 7;
BEGIN;
SAVEPOINT s;
SELECT count(t) FROM asr WHERE k = 3 AND 1 / (id - 25000) <> 7;
ROLLBACK TO s;
SELECT count(t) FROM asr WHERE k = 4;
COMMIT;
SET sift.backend_cache_kb = 1;
SELECT count(t) FROM asr WHERE k = 2;
SELECT count(*) AS granules_kept FROM pg_backend_memory_contexts WHERE name = 'sift cache f2 granule';
DROP TABLE asr;

-- A parallel aggregate scan (par4, leader out, tight cache) that errors mid-scan in workers cleanly unwinds pins, granule buffers, and barrier guards.
CREATE TABLE asr_par (id int, g int, doc jsonb) USING sift_table;
SELECT sift.table_set_paths('asr_par', 'doc', 'doc.* float8') IS NOT NULL AS par_paths_set;
INSERT INTO asr_par SELECT i, i % 7, jsonb_build_object('v', CASE WHEN i % 1000 = 500 THEN 1e-50::float8 ELSE (i % 100)::float8 END) FROM generate_series(1, 100000) i; -- 100k rows spans multiple granules so all 4 parallel workers race on mid-scan abort
VACUUM ANALYZE asr_par;
SET sift.enable_agg = on;
SET sift.agg_force = on;
SET max_parallel_workers_per_gather = 4;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET parallel_leader_participation = off;
SET sift.backend_cache_kb = 1;
DO $$
DECLARE plan text := ''; l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) SELECT g, max((doc->>''v'')::float4) FROM asr_par GROUP BY g' LOOP
		plan := plan || l || E'\n';
	END LOOP;
	IF plan !~ 'Gather' OR plan !~ 'Custom Scan \(Sift Aggregate\)' THEN
		RAISE EXCEPTION 'expected parallel Sift Aggregate plan, got:%', E'\n' || plan;
	END IF;
END $$;
SELECT max((doc->>'v')::float4) FROM asr_par;
SELECT g, max((doc->>'v')::float4) FROM asr_par GROUP BY g;
SELECT count(*) FROM asr_par;
DROP TABLE asr_par;
