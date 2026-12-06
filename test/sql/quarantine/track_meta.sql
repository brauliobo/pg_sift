-- A table whose sift_col index has a damaged metapage keeps taking UPDATE and DELETE: the track_changes triggers do not read block 0 of an index out of service to learn its format,
-- the key journal of a connected parent that left service in the transaction is not appended at its commit, and the join of a child reads the parent from the heap.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.on_corruption = quarantine;
CREATE TABLE dim (k int PRIMARY KEY, a int, b int);
INSERT INTO dim SELECT i, i % 7, i % 3 FROM generate_series(0, 699) i;
CREATE TABLE ev (id int PRIMARY KEY, k int, v int);
INSERT INTO ev SELECT i, i % 750, i % 11 FROM generate_series(1, 3000) i;
CREATE INDEX dim_col ON dim USING sift_col (k, a, b);
CREATE INDEX ev_col ON ev USING sift_col (id, k, v) WITH (connect = 'k -> dim(k)');
ANALYZE dim, ev;

SELECT sift._test_poke('dim_col', 0, 24, 0, 4) IS NULL AS poked;
SELECT sift_helpers.statement_outcome(format($$ %s $$, q), ': ') AS write FROM unnest(ARRAY[
	'UPDATE dim SET a = 9 WHERE k < 10', 'DELETE FROM dim WHERE k BETWEEN 20 AND 30', 'UPDATE dim SET k = k + 10000 WHERE k BETWEEN 40 AND 45',
	'UPDATE dim SET b = 1 WHERE k BETWEEN 50 AND 60']) q;
SELECT index, error_code FROM sift.quarantine;
REINDEX INDEX dim_col;
SELECT stamp FROM sift.col_connection_state('dim_col');

BEGIN;
DELETE FROM dim WHERE k BETWEEN 100 AND 110;
SELECT sift._test_poke('dim_col', 0, 24, 0, 4) IS NULL AS poked;
SAVEPOINT s;
SELECT sift_helpers.statement_outcome($$ UPDATE dim SET a = 9 WHERE k < 10 $$, ': ') AS detecting_write;
ROLLBACK TO s;
COMMIT;
SELECT count(*) AS dim_rows FROM dim;
CREATE FUNCTION join_differ() RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	SET LOCAL sift.agg_force = on;
	CREATE TEMP TABLE agg AS SELECT dim.a, count(*), sum(ev.v) FROM ev JOIN dim ON dim.k = ev.k GROUP BY 1;
	SET LOCAL sift.agg_force = off; SET LOCAL sift.enable_agg = off;
	SELECT count(*) INTO n FROM ((TABLE agg EXCEPT SELECT dim.a, count(*), sum(ev.v) FROM ev JOIN dim ON dim.k = ev.k GROUP BY 1)
		UNION ALL (SELECT dim.a, count(*), sum(ev.v) FROM ev JOIN dim ON dim.k = ev.k GROUP BY 1 EXCEPT TABLE agg)) d;
	DROP TABLE agg;
	RETURN n;
END $$;
SELECT join_differ() AS differ;

-- REINDEX INDEX CONCURRENTLY of a connected format 2.0 parent out of service: the copy takes the triggers of the old index at the swap, and its key journal is complete under them at once
-- (format major 1 re-baselines the log of any concurrent build)
SET sift.test_create_format1 = off;
DROP INDEX ev_col, dim_col;
CREATE INDEX dim_col ON dim USING sift_col (k, a, b);
CREATE INDEX ev_col ON ev USING sift_col (id, k, v) WITH (connect = 'k -> dim(k)');
SELECT sift._test_poke('dim_col', 0, 24, 0, 4) IS NULL AS poked;
SELECT sift_helpers.statement_outcome($$ UPDATE dim SET a = 8 WHERE k BETWEEN 200 AND 210 $$, ': ') AS write;
SELECT index, error_code FROM sift.quarantine;
REINDEX INDEX CONCURRENTLY dim_col;
SELECT count(*) AS quarantined, (SELECT stamp FROM sift.col_connection_state('dim_col')) FROM sift.quarantine;
UPDATE dim SET a = 8 WHERE k BETWEEN 300 AND 310;
SELECT stamp FROM sift.col_connection_state('dim_col');
SELECT join_differ() AS differ;
DROP FUNCTION join_differ;
RESET sift.test_create_format1;

-- In either format a healthy sibling keeps tracking the writes that skip the damaged index (the first write that finds the damage fails once), and REINDEX INDEX CONCURRENTLY
-- of the damaged index puts it back in service
CREATE FUNCTION twin_reads(OUT heap text, OUT by_index text) LANGUAGE plpgsql AS $$
BEGIN
	SET LOCAL enable_indexscan = off; SET LOCAL enable_indexonlyscan = off; SET LOCAL enable_bitmapscan = off;
	SELECT count(*) || '/' || sum(k) INTO heap FROM twin WHERE a = 9;
	SET LOCAL enable_seqscan = off; SET LOCAL enable_indexscan = on; SET LOCAL enable_indexonlyscan = on;
	SELECT count(*) || '/' || sum(k) INTO by_index FROM twin WHERE a = 9;
END $$ SET enable_seqscan = on;
SET sift.test_create_format1 = off;
CREATE TABLE twin (k int PRIMARY KEY, a int, b int) WITH (autovacuum_enabled = false);
INSERT INTO twin SELECT i, i % 7, i % 3 FROM generate_series(0, 699) i;
CREATE INDEX twin_col ON twin USING sift_col (k, a, b);
CREATE INDEX twin_sib ON twin USING sift_col (a, k, b);
SELECT relname, format_major, sift._test_poke('twin_col', 0, 24, 0, 4) IS NULL AS poked FROM pg_class c, sift.status(c.oid) WHERE relname = 'twin_col';
SELECT sift_helpers.statement_outcome(format($$ %s $$, q), ': ') AS write FROM unnest(ARRAY[
	'UPDATE twin SET b = 2 WHERE k < 5', 'UPDATE twin SET a = 9 WHERE k < 10', 'UPDATE twin SET b = 0 WHERE k BETWEEN 3 AND 6',
	'DELETE FROM twin WHERE k IN (1, 2)', 'UPDATE twin SET k = k + 10000 WHERE k = 8']) q;
SELECT index, error_code FROM sift.quarantine;
SELECT * FROM twin_reads();
REINDEX INDEX CONCURRENTLY twin_col;
SELECT count(*) AS quarantined FROM sift.quarantine WHERE index::text = 'twin_col';
UPDATE twin SET a = 9 WHERE k BETWEEN 100 AND 102;
SELECT * FROM twin_reads();
SELECT count(*) AS problems FROM sift.check('twin_col', true);
SELECT count(*) AS problems FROM sift.check('twin_sib', true);
DROP TABLE twin;
SET sift.test_create_format1 = on;
CREATE TABLE twin (k int PRIMARY KEY, a int, b int) WITH (autovacuum_enabled = false);
INSERT INTO twin SELECT i, i % 7, i % 3 FROM generate_series(0, 699) i;
CREATE INDEX twin_col ON twin USING sift_col (k, a, b);
CREATE INDEX twin_sib ON twin USING sift_col (a, k, b);
SELECT relname, format_major, sift._test_poke('twin_col', 0, 24, 0, 4) IS NULL AS poked FROM pg_class c, sift.status(c.oid) WHERE relname = 'twin_col';
SELECT sift_helpers.statement_outcome(format($$ %s $$, q), ': ') AS write FROM unnest(ARRAY[
	'UPDATE twin SET b = 2 WHERE k < 5', 'UPDATE twin SET a = 9 WHERE k < 10', 'UPDATE twin SET b = 0 WHERE k BETWEEN 3 AND 6',
	'DELETE FROM twin WHERE k IN (1, 2)', 'UPDATE twin SET k = k + 10000 WHERE k = 8']) q;
SELECT index, error_code FROM sift.quarantine;
SELECT * FROM twin_reads();
REINDEX INDEX CONCURRENTLY twin_col;
SELECT count(*) AS quarantined FROM sift.quarantine WHERE index::text = 'twin_col';
UPDATE twin SET a = 9 WHERE k BETWEEN 100 AND 102;
SELECT * FROM twin_reads();
SELECT count(*) AS problems FROM sift.check('twin_col', true);
SELECT count(*) AS problems FROM sift.check('twin_sib', true);
DROP TABLE twin;
RESET sift.test_create_format1;

-- REINDEX INDEX CONCURRENTLY of an index whose block 0 is damaged and that no write found yet does not read that block either. A copy that a REINDEX of another index left
-- behind (ready, not valid) and whose block 0 is damaged is not one the writes of this index look at: they are neither skipped nor fail.
SET sift.test_create_format1 = off;
CREATE TABLE twin (k int PRIMARY KEY, a int, b int) WITH (autovacuum_enabled = false);
INSERT INTO twin SELECT i, i % 7, i % 3 FROM generate_series(0, 699) i;
CREATE INDEX twin_col ON twin USING sift_col (k, a, b);
SELECT sift._test_poke('twin_col', 0, 24, 0, 4) IS NULL AS poked;
REINDEX INDEX CONCURRENTLY twin_col;
SELECT index, skipped_writes FROM sift.quarantine WHERE index::text LIKE 'twin%';
SELECT count(*) AS problems FROM sift.check('twin_col', true);
DROP TABLE twin;
CREATE TABLE twin (k int PRIMARY KEY, a int, b int) WITH (autovacuum_enabled = false);
INSERT INTO twin SELECT i, i % 7, i % 3 FROM generate_series(0, 699) i;
CREATE INDEX twin_col ON twin USING sift_col (k, a, b);
CREATE INDEX twin_a ON twin USING sift_col (a, k) WITH (track_changes = 'off');
CREATE INDEX twin_a_ccnew ON twin USING sift_col (a, k) WITH (track_changes = 'off');
UPDATE pg_index SET indisvalid = false WHERE indexrelid = 'twin_a_ccnew'::regclass;
SELECT sift._test_poke('twin_a_ccnew', 0, 24, 0, 4) IS NULL AS poked;
DELETE FROM twin WHERE k BETWEEN 20 AND 25;
DELETE FROM twin WHERE k % 9 = 0;
SELECT index, skipped_writes FROM sift.quarantine WHERE index::text LIKE 'twin%';
SELECT count(*) AS problems FROM sift.check('twin_col', true);
DROP TABLE twin;
RESET sift.test_create_format1;
DROP FUNCTION twin_reads;

DROP TABLE ev, dim;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
