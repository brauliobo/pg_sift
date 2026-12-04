-- What a transaction counted of an index out of service (the writes that skipped it) is handed to the registry when the transaction ends, whichever way: a prepared transaction hands
-- it over at its prepare, as a commit does, before the session goes on to transactions that have nothing to do with the index: another session sees the count.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION dblink;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.on_corruption = quarantine;
SET max_parallel_workers_per_gather = 0;
\set VERBOSITY terse
CREATE FUNCTION pg_temp.state_of(stmt text) RETURNS text LANGUAGE plpgsql AS
$$ BEGIN EXECUTE stmt; RETURN 'ok'; EXCEPTION WHEN OTHERS THEN RETURN SQLSTATE; END $$;

CREATE TABLE pq (id int PRIMARY KEY, g int NOT NULL, v int NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO pq SELECT i, i % 5, hashint4(i) % 100000 FROM generate_series(1, 40000) i;
CREATE INDEX pq_c ON pq USING sift_col (g, id, v) WITH (preagg = off);
VACUUM (FREEZE, ANALYZE) pq;
SELECT count(*) > 0 AS poked FROM (SELECT sift._test_poke('pq_c', b, 8176, 9, 2) FROM sift.col_extents('pq_c'), generate_series(first_block, first_block + nblocks - 1) b
	WHERE what IN ('segment extent', 'part') AND (sift._test_page('pq_c', b)).type = 4) d;
SET sift.agg_force = on;
SELECT pg_temp.state_of($$ SELECT count(*), sum(v) FROM pq WHERE g = 2 $$) AS detecting_statement;
RESET sift.agg_force;
SELECT index, error_code, skipped_writes FROM sift.quarantine;

BEGIN;
INSERT INTO pq VALUES (40001, 1, 1);
PREPARE TRANSACTION 'quarantine_skip';
SELECT format('dbname=%L user=%L port=%L host=%L', current_database(), current_user, current_setting('port'), split_part(current_setting('unix_socket_directories'), ',', 1)) AS conn \gset
SELECT * FROM dblink(:'conn', 'SELECT index::text, skipped_writes FROM sift.quarantine') AS q(index text, skipped_writes int8);
COMMIT PREPARED 'quarantine_skip';
SELECT count(*) AS rows FROM pq;

DROP TABLE pq;
DROP EXTENSION dblink;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
