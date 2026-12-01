-- Parallel SeqScan on a keyed Format 2.0 sift_table prunes partitions, granule spans, zone maps and vectorized rows just like a serial SeqScan, including in self-joins.
CREATE EXTENSION IF NOT EXISTS pg_sift;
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
DROP EXTENSION pg_sift;
