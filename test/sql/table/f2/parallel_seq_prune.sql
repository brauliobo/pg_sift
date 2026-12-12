-- Parallel SeqScan on a keyed Format 2.0 sift_table prunes partitions, granule spans, zone maps and vectorized rows just like a serial SeqScan, including in self-joins.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET sift.enable_agg = off;
SET sift.enable_scan = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;

CREATE TABLE events (id int, k int, v int, payload text) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('events', 'key_order', 'id');
INSERT INTO events SELECT g, g % 100, g, repeat('x', 80) FROM generate_series(1, 40000) g;
VACUUM events;
ANALYZE events;

CREATE FUNCTION plan_buffers(q text, OUT has_parallel bool, OUT blks bigint) LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO plan;
	has_parallel := jsonb_path_exists(plan, '$.** ? (@."Node Type" == "Seq Scan" && @."Parallel Aware" == true)');
	blks := coalesce((plan #>> '{0,Plan,Shared Hit Blocks}')::bigint, 0) +
	        coalesce((plan #>> '{0,Plan,Shared Read Blocks}')::bigint, 0);
END $$;

SET max_parallel_workers_per_gather = 0;
SELECT count(*) AS serial_cnt, sum(v) AS serial_sum FROM events WHERE id BETWEEN 20000 AND 20100;
SELECT blks AS serial_blks FROM plan_buffers('SELECT count(*), sum(v) FROM events WHERE id BETWEEN 20000 AND 20100') \gset

SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;

SELECT count(*) AS par_cnt, sum(v) AS par_sum FROM events WHERE id BETWEEN 20000 AND 20100;
SELECT has_parallel, blks <= 2 * :serial_blks AS par_pruned_ok
FROM plan_buffers('SELECT count(*), sum(v) FROM events WHERE id BETWEEN 20000 AND 20100');

-- Self-join with two parallel SeqScans on the same table and distinct predicates
SELECT count(*) AS self_join_cnt, (SELECT has_parallel FROM plan_buffers('SELECT count(*) FROM (SELECT id FROM events WHERE id BETWEEN 100 AND 110) a JOIN (SELECT id FROM events WHERE id BETWEEN 30000 AND 30010) b ON a.id + 29900 = b.id')) AS self_join_parallel
FROM (SELECT id FROM events WHERE id BETWEEN 100 AND 110) a
JOIN (SELECT id FROM events WHERE id BETWEEN 30000 AND 30010) b ON a.id + 29900 = b.id;

DROP TABLE events;
DROP FUNCTION plan_buffers(text);

\pset format unaligned
SET work_mem = '4MB';
SET maintenance_work_mem = '8MB';
SET sift.test_limits = 'f2_granule_rows=64,l0_slab_flush_rows=64';
CREATE FUNCTION pg_temp.par_scan(regclass, text) RETURNS bigint AS 'pg_sift', 'sift_test_tbl_par_scan' LANGUAGE C STRICT;
CREATE TABLE scan_parts(id int, v int) USING sift_table WITH (autovacuum_enabled = false, parallel_workers = 2);
SELECT sift.table_set_option('scan_parts', 'key_order', 'id');
CREATE TABLE scan_heap AS SELECT i AS id, i % 97 AS v FROM generate_series(1, 16384) i;
\set ECHO none
SELECT format('INSERT INTO scan_parts SELECT i, i %% 97 FROM generate_series(%s, %s) i', g * 64 + 1, g * 64 + 64)
FROM generate_series(0, 255) g \gexec
\set ECHO all
BEGIN;
SELECT pg_temp.par_scan('scan_parts', 'estimate') AS setup_size \gset
SELECT pg_temp.par_scan('scan_parts', 'initialize') AS setup_used \gset
COMMIT;
ANALYZE scan_parts;
SELECT count(*) = 256 AND bool_and(kind = 'immutable' AND rows = 64 AND granules = 1) AS layout FROM sift.parts('scan_parts');

CREATE FUNCTION pg_temp.scan_path(parallel_scan bool, predicate text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE plan jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) SELECT count(*), sum(v) FROM scan_parts ' || predicate INTO plan;
	RETURN jsonb_path_exists(plan, '$.** ? (@."Node Type" == "Seq Scan" && @."Parallel Aware" == $parallel)',
							 jsonb_build_object('parallel', parallel_scan))
		AND coalesce((jsonb_path_query_first(plan, '$.**."Workers Launched"'))::int, 0) = CASE WHEN parallel_scan THEN 2 ELSE 0 END
		AND (plan #>> '{0,Plan,Temp Read Blocks}')::int = 0 AND (plan #>> '{0,Plan,Temp Written Blocks}')::int = 0;
END $$;
SET max_parallel_workers_per_gather = 0;
CREATE FUNCTION pg_temp.scan_work() RETURNS text AS 'pg_sift', 'sift_test_tbl_scan_work' LANGUAGE C;
SELECT pg_temp.scan_path(false, ''), count(*), sum(v) FROM scan_parts;
SELECT pg_temp.scan_work();
SELECT count(*), sum(v) FROM scan_parts WHERE id BETWEEN 4090 AND 4100;
SELECT pg_temp.scan_work();
BEGIN;
DECLARE parts SCROLL CURSOR FOR SELECT id FROM scan_parts;
MOVE ALL IN parts;
SELECT count(*) = 1 AND max(total_bytes) <= 65536 AS bounded FROM pg_backend_memory_contexts WHERE name = 'sift f2 scan';
FETCH LAST IN parts;
MOVE BACKWARD 1088 IN parts;
FETCH BACKWARD IN parts;
FETCH FORWARD IN parts;
FETCH FIRST IN parts;
CLOSE parts;
SELECT pg_temp.scan_work();
COMMIT;
SET max_parallel_workers_per_gather = 2;
SET parallel_leader_participation = off;
SELECT pg_temp.scan_path(true, ''), count(*), sum(v) FROM scan_parts;
RESET parallel_leader_participation;
SELECT pg_temp.scan_path(true, 'WHERE id BETWEEN 4090 AND 4100'), count(*), sum(v) FROM scan_parts WHERE id BETWEEN 4090 AND 4100;
SELECT count(*) AS differences FROM ((TABLE scan_parts EXCEPT ALL TABLE scan_heap) UNION ALL (TABLE scan_heap EXCEPT ALL TABLE scan_parts)) d;
CREATE FUNCTION pg_temp.pages(regclass, int DEFAULT 262144) RETURNS text AS 'pg_sift', 'sift_test_plan_pages' LANGUAGE C STRICT;
SELECT pg_temp.pages('scan_parts');
BEGIN;
SELECT pg_temp.par_scan('scan_parts', 'estimate') <= 262144 AS bounded_dsm;
SELECT pg_temp.par_scan('scan_parts', 'initialize') <= 262144 AS bounded_use;
COMMIT;
BEGIN;
SET LOCAL max_parallel_workers_per_gather = 0;
DECLARE old_parts SCROLL CURSOR FOR SELECT id, v FROM scan_parts;
FETCH 1 IN old_parts;
UPDATE scan_parts SET v = -1 WHERE id = 4097;
MOVE FORWARD 4095 IN old_parts;
FETCH 1 IN old_parts;
SELECT v FROM scan_parts WHERE id = 4097;
ROLLBACK;
VACUUM (FREEZE, ANALYZE) scan_parts;
SELECT count(*) AS parts, sum(granules) AS granules FROM sift.parts('scan_parts');
SELECT pg_temp.pages('scan_parts');
SELECT pg_temp.scan_path(true, ''), count(*), sum(v) FROM scan_parts;
SET max_parallel_workers_per_gather = 0;
SELECT pg_temp.scan_path(false, ''), count(*), sum(v) FROM scan_parts;
SELECT pg_temp.scan_work();
SELECT count(*) AS differences FROM ((TABLE scan_parts EXCEPT ALL TABLE scan_heap) UNION ALL (TABLE scan_heap EXCEPT ALL TABLE scan_parts)) d;
SELECT count(*) AS issues FROM sift.check('scan_parts');
DROP TABLE scan_heap, scan_parts;
RESET sift.test_limits;
\pset format aligned
