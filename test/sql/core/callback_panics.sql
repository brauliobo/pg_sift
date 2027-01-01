-- A callback that panics fails its query with the text of the panic: it gives no answer with rows missing, no false report of a damaged index and no crash, and the session goes on.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
-- many small granules, so that a parallel aggregate over few rows runs on worker threads
SET sift.test_limits = 'f2_granule_rows=512';
CREATE TABLE cbp (id int PRIMARY KEY, grp int NOT NULL, v float8, doc jsonb, items jsonb) WITH (autovacuum_enabled = false);
INSERT INTO cbp SELECT i, i % 7, (i * 37) % 1009, jsonb_build_object('a', i % 5, 'b', i % 3), jsonb_build_array(jsonb_build_object('code', chr(97 + i % 3), 'score', i % 11)) FROM generate_series(1, 20000) i;
CREATE INDEX cbp_col ON cbp USING sift_col (id, grp, v, doc, items) WITH (paths = 'doc.* float8, items[]{code text, score int4}');
VACUUM (FREEZE, ANALYZE) cbp;
CREATE FUNCTION cbp_outcome(q text, fault text DEFAULT '') RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('sift.test_callback_fault', fault, true);
	EXECUTE 'SELECT md5(string_agg(x::text, '','' ORDER BY x::text)) FROM (' || q || ') x' INTO r;
	RETURN r;
EXCEPTION WHEN OTHERS THEN
	RETURN SQLSTATE || ' ' || coalesce(substring(SQLERRM FROM 'injected.*'), SQLERRM);
END $$;
CREATE TABLE cbp_query (callback text PRIMARY KEY, q text);
CREATE TABLE cbp_map (raw text, grp int, name text);
INSERT INTO cbp_map SELECT k, g, k || g % 2 FROM unnest('{a,b}'::text[]) k, generate_series(0, 6) g;
ANALYZE cbp_map;
CREATE INDEX cbp_map_text ON cbp_map USING sift (name) WITH (analyzer = keyword);
INSERT INTO cbp_query VALUES
	('strip_nulling_cb', 'SELECT c.grp, count(*) FROM cbp c WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(c.items) e(code text, score int) JOIN cbp_map m ON m.raw = e.code WHERE m.name = ''a1'') GROUP BY 1'),
	('held_postings', 'SELECT sift.verify(''cbp_map_text'', true)'),
	('top_scan_cb', 'SELECT id, v FROM cbp ORDER BY v DESC, id LIMIT 20'),
	('top_seed_cb', 'SELECT id, v FROM cbp ORDER BY v DESC, id LIMIT 20'),
	('elem_cols_mut_cb', 'SELECT kv.key, count(*) FROM cbp c, jsonb_each(c.doc) kv WHERE kv.key NOT LIKE ''x%'' GROUP BY 1'),
	('sift_f2s3_chk_heap_mark_rs', 'SELECT sift.col_verify(''cbp_col'', true)');
SELECT callback, cbp_outcome(q, callback) AS fails, cbp_outcome(q) = cbp_outcome(q) AS answers_after FROM cbp_query ORDER BY callback;
-- the steps of a parallel aggregate run on worker threads: the error of the query is the panic, not the state of the worker
SET max_parallel_workers_per_gather = 2;
SET sift.agg_force = on;
SET work_mem = '16MB';
SET parallel_setup_cost = 10000000;
SET parallel_tuple_cost = 10000000;
SELECT callback, cbp_outcome(q, callback) AS fails, cbp_outcome(q) = cbp_outcome(q) AS answers_after
FROM unnest('{op_p1,op_p2,group_phase2}'::text[]) callback, (VALUES ('SELECT id, count(*), sum(v) FROM cbp GROUP BY id')) x(q) ORDER BY callback;
RESET work_mem;
RESET sift.agg_force;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
SET max_parallel_workers_per_gather = 0;
-- before the commit a callback may fail the transaction; while the transaction ends it may not, or the abort would start again and again
\set VERBOSITY sqlstate
SELECT pg_backend_pid() AS pid \gset
CREATE TABLE cbp_dirty (id int PRIMARY KEY, grp int, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO cbp_dirty SELECT i, i % 10, jsonb_build_object('v', i % 17 + 0.5) FROM generate_series(1, 2000) i;
CREATE INDEX cbp_dirty_col ON cbp_dirty USING sift_col (id, grp, doc) WITH (paths = 'doc.v float8');
-- the first write to a fresh index publishes through the commit combiner
CREATE TABLE cbp_pub (id int PRIMARY KEY, grp int, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO cbp_pub SELECT * FROM cbp_dirty;
CREATE INDEX cbp_pub_col ON cbp_pub USING sift_col (id, grp, doc) WITH (paths = 'doc.v float8');
SET sift.test_callback_fault = 'publish_batch_cb';
UPDATE cbp_pub SET doc = '{"v": "x"}' WHERE grp = 9 AND id % 50 = 9;
RESET sift.test_callback_fault;
SELECT count(*) AS written, pg_backend_pid() = :pid AS same_backend FROM cbp_pub WHERE doc ->> 'v' = 'x';
SELECT count(*) AS problems FROM sift.check('cbp_pub_col', true);
UPDATE cbp_pub SET doc = '{"v": "x"}' WHERE grp = 9 AND id % 50 = 9;
SELECT count(*) AS written FROM cbp_pub WHERE doc ->> 'v' = 'x';
SELECT count(*) AS problems FROM sift.check('cbp_pub_col', true);
SET sift.test_callback_fault = 'sift_blk_new';
UPDATE cbp_dirty SET doc = '{"v": "x"}' WHERE grp = 9 AND id % 50 = 9;
RESET sift.test_callback_fault;
SELECT count(*) AS written, pg_backend_pid() = :pid AS same_backend FROM cbp_dirty WHERE doc ->> 'v' = 'x';
SET sift.test_callback_fault = 'index_retire_xact';
DROP INDEX cbp_col;
RESET sift.test_callback_fault;
SELECT to_regclass('cbp_col') IS NOT NULL AS rolled_back, pg_backend_pid() = :pid AS same_backend;
SET sift.test_callback_fault = 'sift_tbl_rowlock_xact_callback';
SELECT count(*) FROM cbp;
RESET sift.test_callback_fault;
SELECT pg_backend_pid() = :pid AS same_backend;
\set VERBOSITY default
DROP TABLE cbp, cbp_query, cbp_map, cbp_dirty, cbp_pub;
DROP FUNCTION cbp_outcome(text, text);
