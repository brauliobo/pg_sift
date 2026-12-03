-- A partitioned table whose first leaf is Format 2.0 and another Format 1: the plan over its leaves takes only what both formats serve (sift_store_caps_intersect), so the
-- parallel row Top-N of the morsels of Format 2.0 is never planned over a Format 1 leaf, and the rows come out as the heap's, serial or parallel, on a sift_table and a sift_col.
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET jit = off;

CREATE TABLE mp (id int NOT NULL, k int NOT NULL, v int) PARTITION BY RANGE (k);
SET sift.test_create_format1 = off;
CREATE TABLE mp_2 PARTITION OF mp FOR VALUES FROM (0) TO (100) USING sift_table;
SET sift.test_create_format1 = on;
CREATE TABLE mp_1 PARTITION OF mp FOR VALUES FROM (100) TO (200) USING sift_table;
CREATE TABLE mc (id int NOT NULL, k int NOT NULL, v int) PARTITION BY RANGE (k);
CREATE TABLE mc_2 PARTITION OF mc FOR VALUES FROM (0) TO (100);
CREATE TABLE mc_1 PARTITION OF mc FOR VALUES FROM (100) TO (200);
SET sift.test_create_format1 = off;
CREATE INDEX mc_2_col ON mc_2 USING sift_col (id, k, v);
SET sift.test_create_format1 = on;
CREATE INDEX mc_1_col ON mc_1 USING sift_col (id, k, v);
RESET sift.test_create_format1;
-- 60000 rows: the granules of each leaf that make the planner offer the parallel row Top-N
INSERT INTO mp SELECT i, i % 200, i * 7919 % 100003 FROM generate_series(1, 60000) i;
INSERT INTO mc SELECT * FROM mp;
VACUUM (FREEZE, ANALYZE) mp, mc;
SELECT r::text, f.major AS format FROM unnest(ARRAY['mp_2', 'mp_1', 'mc_2_col', 'mc_1_col']::regclass[]) r, LATERAL sift.index_format(r) f;

CREATE FUNCTION top_rows(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	EXECUTE format('SELECT string_agg(id || '':'' || v, '','' ORDER BY v DESC, id) FROM (%s) t', q) INTO r;
	RETURN r;
END $$;
CREATE FUNCTION parallel_morsels(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE line text;
BEGIN
	FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF line LIKE '%Local Top-N%' THEN RETURN true; END IF;
	END LOOP;
	RETURN false;
END $$;

SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SELECT t, parallel_morsels(format('SELECT id, v FROM %s ORDER BY v DESC LIMIT 5', t)) AS morsels,
	top_rows(format('SELECT id, v FROM %s ORDER BY v DESC LIMIT 5', t)) AS rows FROM unnest(ARRAY['mp', 'mc']) t;
SELECT t, top_rows(format('SELECT id, v FROM %s WHERE k %% 3 = 0 ORDER BY v DESC LIMIT 5', t)) AS filtered FROM unnest(ARRAY['mp', 'mc']) t;
SET max_parallel_workers_per_gather = 0;
SELECT t, top_rows(format('SELECT id, v FROM %s ORDER BY v DESC LIMIT 5', t)) AS serial FROM unnest(ARRAY['mp', 'mc']) t;
SELECT count(*), sum(v) FROM mp;
SELECT count(*), sum(v) FROM mc;

DROP FUNCTION top_rows(text), parallel_morsels(text);
DROP TABLE mp, mc;
