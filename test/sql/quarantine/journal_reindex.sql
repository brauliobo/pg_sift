-- REINDEX INDEX CONCURRENTLY of a Format 2 parent whose block 0 is damaged (quarantined or not yet detected) recovers its bound key journal without reading the damaged metapage
-- through a quarantining path, and explicit track_changes on a nullable unique key stays connectable; answers match stock PostgreSQL.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.on_corruption = quarantine;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE FUNCTION join_differ(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	SET LOCAL sift.agg_force = on;
	EXECUTE 'CREATE TEMP TABLE agg AS ' || q;
	SET LOCAL sift.agg_force = off;
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('SELECT count(*) FROM ((TABLE agg EXCEPT (%s)) UNION ALL ((%s) EXCEPT TABLE agg)) d', q, q) INTO n;
	DROP TABLE agg;
	RETURN n;
END $$;

-- 1. Connected parent with damaged block 0, not yet quarantined: REINDEX CONCURRENTLY rebuilds a working journal and leaves nothing quarantined.
CREATE TABLE dim (k int PRIMARY KEY, a int);
INSERT INTO dim SELECT i, i % 5 FROM generate_series(0, 199) i;
CREATE TABLE ev (id int PRIMARY KEY, k int, v int);
INSERT INTO ev SELECT i, i % 200, i % 7 FROM generate_series(1, 800) i;
CREATE INDEX dim_col ON dim USING sift_col (k, a);
CREATE INDEX ev_col ON ev USING sift_col (id, k, v) WITH (connect = 'k -> dim(k)');
ANALYZE dim, ev;

SELECT sift._test_poke('dim_col', 0, 24, 0, 4) IS NULL AS poked;
REINDEX INDEX CONCURRENTLY dim_col;
SELECT count(*) AS quarantined, (SELECT stamp FROM sift.col_connection_state('dim_col')) FROM sift.quarantine;
UPDATE dim SET a = 9 WHERE k BETWEEN 10 AND 19;
SELECT stamp FROM sift.col_connection_state('dim_col') WHERE records >= 10;
SELECT join_differ('SELECT dim.a, count(*), sum(ev.v) FROM ev JOIN dim ON dim.k = ev.k GROUP BY 1') AS differ;

-- 2. Connected parent already quarantined after a write hits damaged block 0: REINDEX CONCURRENTLY clears quarantine and restores the journal.
SELECT sift._test_poke('dim_col', 0, 24, 0, 4) IS NULL AS poked;
SELECT sift_helpers.statement_outcome($$ UPDATE dim SET a = 8 WHERE k BETWEEN 20 AND 24 $$, ': ') AS write;
SELECT count(*) AS quarantined FROM sift.quarantine;
REINDEX INDEX CONCURRENTLY dim_col;
SELECT count(*) AS quarantined, (SELECT stamp FROM sift.col_connection_state('dim_col')) FROM sift.quarantine;
UPDATE dim SET a = 7 WHERE k BETWEEN 30 AND 39;
SELECT stamp FROM sift.col_connection_state('dim_col') WHERE records >= 10;
SELECT join_differ('SELECT dim.a, count(*), sum(ev.v) FROM ev JOIN dim ON dim.k = ev.k GROUP BY 1') AS differ;

-- 3. Explicit track_changes on a nullable unique column stays connectable and tracks updates to NULL-keyed rows.
CREATE TABLE dim_null (ref_id int UNIQUE, link_id int NOT NULL, val int);
INSERT INTO dim_null SELECT CASE WHEN i = 5 THEN NULL ELSE i END, i, i * 3 FROM generate_series(0, 49) i;
CREATE TABLE ev_null (id int PRIMARY KEY, ref_id int, link_id int);
INSERT INTO ev_null SELECT i, i % 50, i % 50 FROM generate_series(1, 400) i;
CREATE INDEX dim_null_col ON dim_null USING sift_col (ref_id, link_id, val) WITH (track_changes = 'ref_id');
CREATE INDEX ev_null_col ON ev_null USING sift_col (id, ref_id, link_id) WITH (connect = 'ref_id -> dim_null(ref_id)');
VACUUM (FREEZE, ANALYZE) dim_null, ev_null;
SELECT join_differ('SELECT count(*), sum(d.val) FROM ev_null f JOIN dim_null d ON f.link_id = d.link_id') AS differ;
UPDATE dim_null SET val = 999 WHERE link_id = 5;
SELECT join_differ('SELECT count(*), sum(d.val) FROM ev_null f JOIN dim_null d ON f.link_id = d.link_id') AS differ;

DROP FUNCTION join_differ(text);
DROP TABLE ev_null, dim_null, ev, dim;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
