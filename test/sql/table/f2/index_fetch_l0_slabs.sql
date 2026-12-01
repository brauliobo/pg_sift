-- Point TID fetch across 32 un-flushed 200-row L0 slabs via a secondary B-tree index:
-- prunes slabs by TID envelope, extracts only the matching row, and skips in-memory part builds.
\set ON_ERROR_STOP on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
DO $$ BEGIN PERFORM set_config('sift.test_create_format1', 'off', false); EXCEPTION WHEN OTHERS THEN NULL; END $$;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE items (id bigint PRIMARY KEY, k bigint NOT NULL, v int NOT NULL, payload text NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('items', 'key_order', 'k');
SELECT sift._test_f2_split_many('items', 1, NULL, 31, 1000) = 31 AS partitions_created;

CREATE PROCEDURE pg_temp.load_slabs() LANGUAGE plpgsql AS $$
BEGIN
	FOR p IN 0..31 LOOP
		INSERT INTO items
		SELECT p * 200 + i, p * 1000 + i, ((p * 200 + i) * 7919) % 6400, 'p-' || (p * 200 + i)
		FROM generate_series(1, 200) i;
		COMMIT;
	END LOOP;
END $$;
CALL pg_temp.load_slabs();

CREATE INDEX items_v_idx ON items (v);
ANALYZE items;

SELECT count(*) = 0 AS zero_flushed_parts FROM sift.parts('items') WHERE kind = 'immutable';
SELECT count(*) FILTER (WHERE has_slab) = 32 AS thirty_two_slabs FROM sift._test_f2_partitions('items');

CREATE FUNCTION pg_temp.fetch_check(OUT row_cnt bigint, OUT sum_id bigint, OUT digest text, OUT fast boolean, OUT uses_index_scan boolean, OUT bounded_buffers boolean) LANGUAGE plpgsql AS $$
DECLARE
	t0 timestamptz;
	t1 timestamptz;
	plan jsonb;
BEGIN
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('enable_seqscan', 'off', true);
	PERFORM set_config('enable_bitmapscan', 'off', true);
	t0 := clock_timestamp();
	SELECT count(*), sum(id), md5(string_agg(id || ':' || k || ':' || v || ':' || payload, ',' ORDER BY id))
	INTO row_cnt, sum_id, digest
	FROM (SELECT id, k, v, payload FROM items WHERE v >= 1000 AND v < 1500 ORDER BY id OFFSET 0) s;
	t1 := clock_timestamp();
	fast := (t1 - t0) < interval '1 second';
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) SELECT id, k, v, payload FROM items WHERE v >= 1000 AND v < 1500' INTO plan;
	uses_index_scan := (plan #>> '{0,Plan,Node Type}') = 'Index Scan';
	bounded_buffers := (plan #>> '{0,Plan,Shared Hit Blocks}')::bigint + (plan #>> '{0,Plan,Shared Read Blocks}')::bigint < 2000;
END $$;

SELECT row_cnt, sum_id, digest, fast, uses_index_scan, bounded_buffers FROM pg_temp.fetch_check();

SET enable_indexscan = off;
SET enable_bitmapscan = off;
SELECT count(*) = 500 AS exact_count,
	md5(string_agg(id || ':' || k || ':' || v || ':' || payload, ',' ORDER BY id)) AS seq_digest
FROM items
WHERE v >= 1000 AND v < 1500;
RESET enable_indexscan;
RESET enable_bitmapscan;

DROP TABLE items;
DROP EXTENSION pg_sift_test, pg_sift;
