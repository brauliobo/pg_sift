-- The same cache for a dimension that is the parent of a connection of Format 1 (the fact table's index is Format 2.0, the parent's index and its child are Format 1): the journal is asked through the
-- same route, and every write or DDL of the parent makes the next statement read it again. Testing build only: only it can make a Format 1 index.
CREATE EXTENSION pg_sift_helpers;
CREATE EXTENSION pg_sift_test;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET enable_hashagg = off;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_nestloop = off;
SET client_min_messages = warning;

SET sift.test_create_format1 = on;
CREATE TABLE dim (k int PRIMARY KEY, a int, b int, flag bool) WITH (autovacuum_enabled = false);
INSERT INTO dim SELECT i, i % 7, i % 3, i % 5 = 0 FROM generate_series(0, 699) i;
CREATE TABLE kid (id int PRIMARY KEY, k int) WITH (autovacuum_enabled = false);
INSERT INTO kid SELECT i, i % 700 FROM generate_series(1, 500) i;
CREATE INDEX dim_col ON dim USING sift_col (k, a, b, flag);
CREATE INDEX kid_col ON kid USING sift_col (id, k) WITH (connect = 'k -> dim(k)');
SET sift.test_create_format1 = off;
CREATE TABLE ev (id int PRIMARY KEY, k int, v int) WITH (autovacuum_enabled = false);
INSERT INTO ev SELECT i, CASE WHEN i % 211 = 0 THEN NULL ELSE i % 750 END, i % 11 FROM generate_series(1, 3000) i;
CREATE INDEX ev_col ON ev USING sift_col (id, k, v);
VACUUM (FREEZE, ANALYZE) ev, dim, kid;
SELECT relation::text, format_major FROM sift.status() WHERE relation::text IN ('dim_col', 'kid_col', 'ev_col') ORDER BY 1;

CREATE TABLE shapes (n int, sql text);
INSERT INTO shapes VALUES
 (1, $q$SELECT dim.a, count(*), sum(ev.v) FROM ev JOIN dim ON dim.k = ev.k GROUP BY 1 ORDER BY 1$q$),
 (2, $q$SELECT dim.a, dim.b, count(*) FROM ev LEFT JOIN dim ON dim.k = ev.k GROUP BY 1, 2 ORDER BY 1, 2$q$);
CREATE FUNCTION cache(sql text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; BEGIN
	PERFORM set_config('sift.enable_agg', 'true', true);
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || sql LOOP
		IF l LIKE '%Lookup Cache:%' THEN RETURN trim(split_part(l, ':', 2)); END IF;
	END LOOP;
	RETURN 'none';
END $$;
CREATE FUNCTION engaged(sql text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text; BEGIN
	PERFORM set_config('sift.enable_agg', 'true', true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || sql LOOP
		IF l ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)' THEN RETURN true; END IF;
	END LOOP;
	RETURN false;
END $$;
-- the first statement after a change says what it did with the dimensions, the second what the next one does
CREATE FUNCTION report(label text, upto int DEFAULT 1) RETURNS TABLE (stage text, shape int, first_statement text, same_answers bool, next_statement text) LANGUAGE plpgsql AS $$
DECLARE s record; f text; ok bool; BEGIN
	FOR s IN SELECT * FROM shapes WHERE n <= upto ORDER BY n LOOP
		f := cache(s.sql);
		ok := sift_helpers.answer(s.sql, true) IS NOT DISTINCT FROM sift_helpers.answer(s.sql, false);
		RETURN QUERY SELECT label, s.n, f, ok, cache(s.sql);
	END LOOP;
END $$;
SELECT n, engaged(sql) AS engine FROM shapes ORDER BY n;
SELECT * FROM report('built', 2);
UPDATE dim SET a = 6, flag = NULL WHERE k % 31 = 0;
SELECT * FROM report('payload update');
UPDATE dim SET k = k + 100000 WHERE k % 97 = 0;
SELECT * FROM report('key update');
DELETE FROM dim WHERE k % 53 = 0;
SELECT * FROM report('delete');
INSERT INTO dim SELECT i, 1, 1, true FROM generate_series(700, 749) i;
SELECT * FROM report('insert');
BEGIN;
UPDATE dim SET b = 2 WHERE k % 17 = 0;
SELECT * FROM report('in the transaction', 2);
ROLLBACK;
SELECT * FROM report('after the abort');
UPDATE kid SET k = k + 1 WHERE id % 7 = 0;
SELECT * FROM report('child write');
ALTER TABLE dim ADD COLUMN extra int DEFAULT 5;
SELECT * FROM report('add column');
REINDEX INDEX dim_col;
SELECT * FROM report('reindex');
TRUNCATE dim;
SELECT * FROM report('truncate', 2);
INSERT INTO dim SELECT i, i % 7, i % 3, i % 5 = 0 FROM generate_series(0, 299) i;
SELECT * FROM report('refilled');

-- Join on k so rows with a NULL tracking key still contribute to the aggregate.
SET sift.test_create_format1 = on;
CREATE TABLE dim_ref (ref_id int UNIQUE NOT NULL, k int UNIQUE, a int) WITH (fillfactor = 80, autovacuum_enabled = false);
INSERT INTO dim_ref SELECT i, i, i % 7 FROM generate_series(1, 699) i;
CREATE INDEX dim_ref_col ON dim_ref USING sift_col (ref_id) WITH (track_changes = 'ref_id');
CREATE TABLE ev_f1 (LIKE ev);
INSERT INTO ev_f1 SELECT * FROM ev;
CREATE INDEX ev_f1_col ON ev_f1 USING sift_col (id, k, v) WITH (connect = 'k -> dim_ref(ref_id)');
CREATE TABLE ev_f1_tbl (LIKE ev) USING sift_table;
INSERT INTO ev_f1_tbl SELECT * FROM ev;
VACUUM (FREEZE, ANALYZE) dim_ref, ev_f1, ev_f1_tbl;
SELECT relation::text, format_major FROM sift.status() WHERE relation::text IN ('dim_ref_col', 'ev_f1_col', 'ev_f1_tbl') ORDER BY 1;

TRUNCATE shapes;
INSERT INTO shapes
SELECT n, format('SELECT d.a, count(*), sum(e.v) FROM %I e JOIN dim_ref d ON d.k = e.k GROUP BY 1 ORDER BY 1', fact)
FROM (VALUES (1, 'ev_f1'), (2, 'ev_f1_tbl')) AS facts(n, fact);
SELECT n, engaged(sql) AS engine FROM shapes ORDER BY n;
SELECT * FROM report('not null', 2);
ALTER TABLE dim_ref ALTER COLUMN ref_id DROP NOT NULL;
INSERT INTO dim_ref VALUES (NULL, 700, 10);
SELECT * FROM report('after null insert', 2);
BEGIN;
UPDATE dim_ref SET a = 11 WHERE ref_id IS NULL;
SELECT pg_stat_get_xact_tuples_hot_updated('dim_ref'::regclass) AS hot_updates;
COMMIT;
SELECT * FROM report('after null update', 2);
DELETE FROM dim_ref WHERE ref_id IS NULL;
SELECT * FROM report('after null delete', 2);

\pset format unaligned
ALTER TABLE dim_ref ALTER COLUMN ref_id SET NOT NULL;
SELECT heap_free FROM sift.col_tracking('dim_ref_col');
SET sift.agg_force = on;
SELECT engaged('SELECT count(*) FROM dim_ref') AS sift_scan,
       sift_helpers.answer('SELECT count(*) FROM dim_ref', true) =
       sift_helpers.answer('SELECT count(*) FROM dim_ref', false) AS same_count;
RESET sift.agg_force;
SELECT * FROM report('not null restored', 2);

REINDEX INDEX dim_ref_col;
ALTER TABLE dim_ref ALTER COLUMN ref_id DROP NOT NULL;
INSERT INTO dim_ref VALUES (NULL, 700, 12);
DO $$ BEGIN
  IF current_setting('server_version_num')::int >= 180000 THEN
    EXECUTE 'ALTER TABLE dim_ref ADD CONSTRAINT dim_ref_nn NOT NULL ref_id NOT VALID';
  END IF;
END $$;
SELECT heap_free FROM sift.col_tracking('dim_ref_col');
ALTER INDEX dim_ref_col SET (track_changes = 'ref_id');
SELECT * FROM report('before validation', 2);
DELETE FROM dim_ref WHERE ref_id IS NULL;
DO $$ BEGIN
  IF current_setting('server_version_num')::int >= 180000 THEN
    EXECUTE 'ALTER TABLE dim_ref VALIDATE CONSTRAINT dim_ref_nn';
  ELSE
    ALTER TABLE dim_ref ALTER COLUMN ref_id SET NOT NULL;
  END IF;
END $$;
SELECT heap_free FROM sift.col_tracking('dim_ref_col');
SELECT * FROM report('after validation', 2);

CREATE TABLE nullable_int (ref_id int UNIQUE NOT NULL, payload int) WITH (fillfactor = 80, autovacuum_enabled = false);
INSERT INTO nullable_int VALUES (0, 10), (1, 20), (2, 30);
CREATE INDEX nullable_int_col ON nullable_int USING sift_col (ref_id) WITH (track_changes = 'ref_id');
VACUUM (FREEZE, ANALYZE) nullable_int;
ALTER TABLE nullable_int ALTER COLUMN ref_id DROP NOT NULL;
UPDATE nullable_int SET ref_id = NULL WHERE ref_id = 1;
SELECT NOT EXISTS (
  SELECT FROM sift._test_col_log_entries('nullable_int_col') WHERE kind = 2 AND tid = (SELECT ctid FROM nullable_int WHERE ref_id = 0)
) AS zero_has_no_tombstone;
DELETE FROM nullable_int WHERE ref_id IS NULL;
VACUUM nullable_int;
ALTER TABLE nullable_int ALTER COLUMN ref_id SET NOT NULL;
UPDATE nullable_int SET payload = 11 WHERE ref_id = 0;
SET sift.agg_force = on;
SELECT engaged(q) AS sift_scan, sift_helpers.answer(q, true) = sift_helpers.answer(q, false) AS same_count_and_sum
FROM (VALUES ('SELECT count(*), sum(ref_id) FROM nullable_int')) AS queries(q);

CREATE TABLE nullable_text (ref_id text UNIQUE NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO nullable_text VALUES ('k1'), ('k2'), ('k3');
CREATE INDEX nullable_text_col ON nullable_text USING sift_col (ref_id) WITH (track_changes = 'ref_id');
ALTER TABLE nullable_text ALTER COLUMN ref_id DROP NOT NULL;
UPDATE nullable_text SET ref_id = NULL WHERE ref_id = 'k1';
SELECT engaged(q) AS sift_scan, sift_helpers.answer(q, true) = sift_helpers.answer(q, false) AS same_count_and_sum
FROM (VALUES ('SELECT count(*), sum(length(ref_id)) FROM nullable_text')) AS queries(q);
RESET sift.agg_force;

-- Start a fresh backend for each write and count its HOT updates before commit or rollback.
CREATE EXTENSION dblink;
CREATE FUNCTION pg_temp.hot_write(target regclass, stmt text, undo bool DEFAULT false) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE hot bigint;
BEGIN
  PERFORM dblink_connect('writer', format('dbname=%L user=%L port=%L host=%L',
    current_database(), current_user, current_setting('port'), current_setting('unix_socket_directories')));
  PERFORM dblink_exec('writer', 'BEGIN');
  IF undo THEN PERFORM dblink_exec('writer', 'SAVEPOINT s'); END IF;
  PERFORM dblink_exec('writer', stmt);
  SELECT n INTO STRICT hot FROM dblink('writer', format(
    'SELECT pg_stat_get_xact_tuples_hot_updated(%s)', target::oid)) AS stat(n bigint);
  IF undo THEN PERFORM dblink_exec('writer', 'ROLLBACK TO SAVEPOINT s'); END IF;
  PERFORM dblink_exec('writer', 'COMMIT');
  PERFORM dblink_disconnect('writer');
  RETURN hot;
END $$;

SET sift.test_create_format1 = on;
CREATE TABLE hot_key (k int PRIMARY KEY, payload int, indexed int NOT NULL)
WITH (fillfactor = 70, autovacuum_enabled = false);
CREATE TABLE hot_ctid (LIKE hot_key INCLUDING ALL) WITH (fillfactor = 70, autovacuum_enabled = false);
INSERT INTO hot_key VALUES (1, 10, 0), (2, 20, 0);
INSERT INTO hot_ctid SELECT * FROM hot_key;
CREATE INDEX hot_key_col ON hot_key USING sift_col (k) WITH (track_changes = 'k');
CREATE INDEX hot_key_other ON hot_key USING sift_col (k, indexed) WITH (track_changes = 'k');
CREATE UNIQUE INDEX hot_ctid_pair ON hot_ctid (k, indexed);
CREATE INDEX hot_ctid_col ON hot_ctid USING sift_col (k, indexed) WITH (track_changes = 'ctid');
CREATE TABLE hot_partial (LIKE hot_key INCLUDING ALL) WITH (fillfactor = 70, autovacuum_enabled = false);
INSERT INTO hot_partial SELECT * FROM hot_key;
CREATE UNIQUE INDEX hot_partial_pair ON hot_partial (k, indexed) WHERE k = 1;
CREATE INDEX hot_partial_col ON hot_partial USING sift_col (k, indexed) WITH (track_changes = 'ctid') WHERE k = 1;
CREATE TABLE hot_fact (id int PRIMARY KEY, k int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO hot_fact VALUES (1, 1), (2, 1), (3, 2);
CREATE INDEX hot_fact_key ON hot_fact USING sift_col (id, k) WITH (connect = 'k -> hot_key(k)');
SET sift.test_create_format1 = off;
CREATE INDEX hot_fact_ctid ON hot_fact USING sift_col (id, k) WITH (scope = 'indexed: k -> hot_ctid(k, indexed) using hot_ctid_pair');
CREATE INDEX hot_fact_partial ON hot_fact USING sift_col (id, k) WITH (scope = 'indexed: k -> hot_partial(k, indexed) using hot_partial_pair');
VACUUM (FREEZE, ANALYZE) hot_key, hot_ctid, hot_partial, hot_fact;

SET sift.agg_force = on;
CREATE FUNCTION pg_temp.hot_reads() RETURNS TABLE (tracking text, lookup text, n bigint, total bigint, witnesses bigint)
LANGUAGE plpgsql AS $$
DECLARE
  q text;
  idx regclass;
BEGIN
  FOREACH tracking IN ARRAY ARRAY['key', 'ctid'] LOOP
    q := format('SELECT count(*), sum(d.payload) FROM hot_fact f JOIN %I d ON d.k = f.k', 'hot_' || tracking);
    idx := ('hot_' || tracking || '_col')::regclass;
    lookup := cache(q);
    EXECUTE q INTO n, total;
    SELECT count(*) INTO witnesses FROM sift._test_col_log_entries(idx) WHERE kind = 4 AND flags & 1 = 1;
    RETURN NEXT;
  END LOOP;
END $$;

SELECT 'cold' AS stage, * FROM pg_temp.hot_reads();
SELECT 'warm' AS stage, * FROM pg_temp.hot_reads();
SELECT pg_temp.hot_write('hot_key', 'UPDATE hot_key SET payload = 11 WHERE k = 1') AS key_hot;
SELECT pg_temp.hot_write('hot_ctid', 'UPDATE hot_ctid SET payload = 11 WHERE k = 1') AS ctid_hot;
SELECT 'committed' AS stage, * FROM pg_temp.hot_reads();
SELECT pg_temp.hot_write('hot_key', 'UPDATE hot_key SET payload = 99 WHERE k = 2', true) AS key_hot_rolled_back;
SELECT pg_temp.hot_write('hot_ctid', 'UPDATE hot_ctid SET payload = 99 WHERE k = 2', true) AS ctid_hot_rolled_back;
SELECT 'rolled back' AS stage, * FROM pg_temp.hot_reads();

SELECT pg_temp.hot_write('hot_key', 'UPDATE hot_key SET payload = payload + 10, indexed = k - 1') AS one_hot_of_two;
SELECT 'mixed' AS stage, * FROM pg_temp.hot_reads();
SELECT count(*) FILTER (WHERE flags & 1 = 1) AS hot, count(*) FILTER (WHERE flags & 2 = 2) AS kept
FROM sift._test_col_log_entries('hot_key_col') WHERE kind = 4;
SELECT stamp FROM sift.col_connection_state('hot_partial_col');
SELECT pg_temp.hot_write('hot_partial', 'UPDATE hot_partial SET payload = payload + 1') AS partial_hot;
SELECT count(*) AS ended FROM sift._test_col_log_entries('hot_partial_col') WHERE kind IN (1, 2, 4);
SELECT complete, heap_free FROM sift.col_tracking('hot_partial_col');
RESET sift.agg_force;

DROP TABLE hot_fact, hot_key, hot_ctid, hot_partial;
DROP EXTENSION dblink;

DROP TABLE nullable_int, nullable_text;
DROP FUNCTION report(text, int), engaged(text), cache(text);
DROP TABLE shapes, ev, kid, dim, ev_f1, ev_f1_tbl, dim_ref;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift_helpers;
