-- The registry of damaged indexes forgets a file no index has any more: once REINDEX gives the index another file, or DROP INDEX takes it, sift._quarantine() lists it no more,
-- and the count of the entries in force drops with it. A DROP or REINDEX that rolls back forgets nothing, even when the dropping transaction reads the registry.
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET sift.on_corruption = quarantine;
CREATE TABLE qr (id int, v int);
INSERT INTO qr SELECT i, i % 7 FROM generate_series(1, 20000) i;
CREATE INDEX qr_idx ON qr USING sift_col (id, v);
ANALYZE qr;
CREATE FUNCTION damage() RETURNS bool LANGUAGE sql AS $$
	SELECT bool_and(sift._test_poke('qr_idx', first_block, 8176, 9, 2) IS NOT NULL) FROM (SELECT min(first_block) AS first_block FROM sift.col_extents('qr_idx')
		WHERE what IN ('segment extent', 'part')) s;
	SELECT sift_helpers.statement_outcome($q$ SELECT count(*) FROM qr WHERE v = 3 $q$, ': ') <> 'ok';
$$;

SELECT damage() AS detected;
SELECT count(*) AS listed FROM sift._quarantine() WHERE index = 'qr_idx'::regclass;
SELECT in_force, count_right FROM sift._test_quarantine_active();
SELECT 'qr_idx'::regclass::oid AS qr_oid \gset
BEGIN;
DROP INDEX qr_idx;
SELECT count(*) AS listed_in_dropping_xact FROM sift._quarantine() WHERE index = :qr_oid;
ROLLBACK;
SELECT count(*) AS listed_after_rollback FROM sift._quarantine() WHERE index = 'qr_idx'::regclass;
SELECT in_force, count_right FROM sift._test_quarantine_active();
REINDEX INDEX qr_idx;
SELECT count(*) AS listed_after_reindex FROM sift._quarantine() WHERE index = 'qr_idx'::regclass;
SELECT in_force, count_right FROM sift._test_quarantine_active();

SELECT damage() AS detected_again;
SELECT count(*) AS listed FROM sift._quarantine() WHERE index = 'qr_idx'::regclass;
SELECT 'qr_idx'::regclass::oid AS gone_oid \gset
DROP INDEX qr_idx;
SELECT count(*) AS listed_after_drop FROM sift._quarantine() WHERE index = :gone_oid;
SELECT in_force, count_right FROM sift._test_quarantine_active();
SELECT count(*) FROM qr WHERE v = 3;

DROP TABLE qr;
DROP FUNCTION damage();
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
