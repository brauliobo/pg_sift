-- The stamps of a connected index are in the schema of each segment, so what writes the segment's header again without writing its rows keeps them (docs/COL-CONNECT.md): VACUUM writing a
-- net pre-aggregate sidecar, and the space step moving a large segment down into free blocks (a relocation copies its pages under a new generation). The segments keep their stamps and
-- the fill state, and the found-flag plan answers with the rows of the normal plan after each.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
-- Format 1: the connection stamps and journals are Format 1.
SET sift.test_create_format1 = on;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.agg_force = on;
SET sift.backend_cache_kb = 0;
SET sift.shared_cache_kb = 0;

CREATE FUNCTION found_run(q text, OUT same boolean, OUT proofs int) LANGUAGE plpgsql AS $$
DECLARE
	p jsonb;
	a text;
	b text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF, FORMAT JSON) ' || q INTO p;
	EXECUTE 'SELECT coalesce(json_agg(t)::text, '''') FROM (' || q || ') t' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT coalesce(json_agg(t)::text, '''') FROM (' || q || ') t' INTO b;
	SET LOCAL sift.enable_agg = on;
	same := a = b;
	proofs := coalesce(jsonb_path_query_first(p, '$.**."Lookup Existence Proofs"')::text::int, 0);
END $$;

CREATE FUNCTION check_all() RETURNS TABLE (joined boolean, anti boolean, flags_used boolean) LANGUAGE sql AS $$
	SELECT (SELECT same FROM found_run('SELECT count(*), sum(e.amount) FROM ev e JOIN dim d ON d.id = e.dim_id')),
		   (SELECT same FROM found_run('SELECT count(*) FROM ev e WHERE NOT EXISTS (SELECT 1 FROM dim d WHERE d.id = e.dim_id)')),
		   (SELECT proofs > 0 FROM found_run('SELECT count(*), sum(e.amount) FROM ev e JOIN dim d ON d.id = e.dim_id'))
$$;

CREATE TABLE dim (id int PRIMARY KEY, label text) WITH (autovacuum_enabled = false);
INSERT INTO dim SELECT i, 'l' || i FROM generate_series(1, 500) i;
CREATE INDEX dim_col ON dim USING sift_col (id, label);
CREATE TABLE ev (id int, dim_id int, amount int, pad text) WITH (autovacuum_enabled = false);
INSERT INTO ev SELECT i, CASE WHEN i % 97 = 0 THEN NULL WHEN i % 89 = 0 THEN 9999 ELSE 1 + i % 500 END, i % 100,
	   md5(i::text) || md5((i + 1)::text) || md5((i + 2)::text) FROM generate_series(1, 60000) i;
CREATE INDEX ev_col ON ev USING sift_col (id, dim_id, amount, pad) WITH (connect = 'dim_id -> dim(id)');
INSERT INTO ev SELECT i, 1 + i % 500, i % 100, md5(i::text) || md5((i + 1)::text) || md5((i + 2)::text) FROM generate_series(60001, 120000) i;
VACUUM (FREEZE, DISABLE_PAGE_SKIPPING) ev;
SELECT sift.col_promote('ev_col') >= 0 AS promoted;
SELECT sift.col_merge('ev_col', true) > 0 AS merged;

-- one segment, filled under one stamp
CREATE TEMP TABLE before AS SELECT * FROM sift._test_col_conn_stamps('ev_col');
SELECT count(*) AS stamps, count(*) FILTER (WHERE lineage <> 0) AS stamped FROM before;
SELECT fill FROM sift.col_connections WHERE child = 'ev_col'::regclass;
SELECT * FROM check_all();

CREATE FUNCTION file_x100() RETURNS int LANGUAGE sql AS $$
	SELECT (100 * relation_blocks * 8192 / (SELECT sum(bytes) FROM sift.col_sections('ev_col') WHERE section <> 'free'))::int FROM sift.col_index_info('ev_col') $$;
-- the space step shifts the runs of the segment down into the free blocks under it (the file is twice the segment after the merge)
SELECT file_x100() > 170 AS file_twice_the_segment;
VACUUM ev;
SELECT file_x100() < 115 AS file_near_the_segment;
SELECT (SELECT count(*) FROM sift._test_col_conn_stamps('ev_col') n JOIN before b USING (ordinal, lineage, horizon)) AS same_stamps,
       (SELECT count(*) FROM before) AS stamps;
SELECT fill FROM sift.col_connections WHERE child = 'ev_col'::regclass;
SELECT * FROM check_all();

-- a few dead rows: VACUUM writes the net sidecar of the units that hold them and leaves the segment as it is
DELETE FROM ev WHERE id % 500 = 7;
VACUUM ev;
SELECT count(*) AS net_segments FROM sift.col_segments('ev_col') s WHERE kind = 'immutable' AND preagg_bytes > 0 AND dead_rows > 0;
SELECT (SELECT count(*) FROM sift._test_col_conn_stamps('ev_col') n JOIN before b USING (ordinal, lineage, horizon)) AS same_stamps,
       (SELECT count(*) FROM before) AS stamps;
SELECT fill FROM sift.col_connections WHERE child = 'ev_col'::regclass;
SELECT * FROM check_all();

SELECT sift.col_verify('ev_col', true);

DROP FUNCTION file_x100();
DROP FUNCTION check_all();
DROP TABLE ev, dim;
DROP FUNCTION found_run(text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
