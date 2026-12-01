-- Parallel ranked scan with 100% score ties, unpromoted write buffer, and 500-term prefix expansion
-- under tight work_mem: workers and emitter must spill ties/hits rather than failing work_mem or MaxAllocSize.
CREATE EXTENSION pg_sift;
\ir test/common/sql/bm25/plan.sql

CREATE TABLE docs (id int PRIMARY KEY, body text, pad text) WITH (autovacuum_enabled = off, parallel_workers = 2);
ALTER TABLE docs ALTER COLUMN pad SET STORAGE PLAIN;

CREATE FUNCTION doc_text(i int) RETURNS text LANGUAGE sql IMMUTABLE AS $$
	SELECT 'tie p' || lpad((i % 500)::text, 3, '0')
$$;

INSERT INTO docs SELECT i, doc_text(i), repeat('x', 1500) FROM generate_series(1, 2000) i;
CREATE INDEX docs_idx ON docs USING sift (body) WITH (write_buffer_limit = 64);
SELECT sift.promote('docs_idx') IS NOT NULL AS promoted;
-- Leave unpromoted rows in write buffer
INSERT INTO docs SELECT i, doc_text(i), repeat('x', 1500) FROM generate_series(2001, 2500) i;
ANALYZE docs;

CREATE FUNCTION run_mode(q text, k int, mode text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('work_mem', '64kB', true);
	PERFORM set_config('sift.max_expansions', '1000', true);
	PERFORM set_config('sift.parallel_scan', 'on', true);
	PERFORM set_config('max_parallel_workers_per_gather', CASE WHEN mode LIKE 'par%' THEN '2' ELSE '0' END, true);
	PERFORM set_config('parallel_setup_cost', '0', true);
	PERFORM set_config('parallel_tuple_cost', '0', true);
	PERFORM set_config('min_parallel_index_scan_size', '0', true);
	PERFORM set_config('parallel_leader_participation', (mode <> 'par_workers')::text, true);
	EXECUTE format('SELECT md5(string_agg(id::text, '','')) || '':'' || count(*)::text FROM (SELECT id FROM docs WHERE body @@> %L ORDER BY sift.score(ctid) DESC, id LIMIT %s) t', q, k) INTO r;
	RETURN r;
END $$ SET work_mem = '64kB';

CREATE FUNCTION run_all(q text, k int) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('work_mem', '4MB', true);
	PERFORM set_config('sift.max_expansions', '1000', true);
	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	EXECUTE format('SELECT md5(string_agg(id::text, '','')) || '':'' || count(*)::text FROM (SELECT id FROM (SELECT id, sift.score(ctid) AS s FROM docs WHERE body @@> %L) a ORDER BY s DESC, id LIMIT %s) t', q, k) INTO r;
	RETURN r;
END $$;

-- Verify parallel plan is chosen
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_index_scan_size = 0;
SELECT sift_plan('SELECT id FROM docs WHERE body @@> ''tie'' ORDER BY sift.score(ctid) DESC, id LIMIT 10') LIKE '%Gather Merge%' AS parallel_plan;
RESET max_parallel_workers_per_gather;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_index_scan_size;

-- Exact parity across serial, leader+workers, workers-only, and unbounded oracle for 100% ties and 500-term prefix expansion
SELECT q, k,
	run_mode(q, k, 'ser') = run_all(q, k) AS ser_ok,
	run_mode(q, k, 'par') = run_all(q, k) AS par_ok,
	run_mode(q, k, 'par_workers') = run_all(q, k) AS workers_ok
FROM unnest(ARRAY['tie', 'p*']) q, unnest(ARRAY[10, 500, 2500]) k
ORDER BY 1, 2;

DROP FUNCTION sift_plan(text), run_mode(text, int, text), run_all(text, int), doc_text(int);
DROP TABLE docs;
DROP EXTENSION pg_sift;
