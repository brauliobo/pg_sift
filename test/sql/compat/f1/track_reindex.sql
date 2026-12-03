-- A Format 1 sift_col index with track_changes (ctid and a key) moved to Format 2.0 by REINDEX INDEX CONCURRENTLY: its Format 1 triggers stay with the index, and UPDATE, DELETE and
-- the reads that follow answer as the heap. The maintenance of the index replaces the triggers of the other format (a statement trigger of each event, for a key; a row trigger of
-- each event, for ctid, which hear the same rows but are not its shape) by its own one, so no table keeps two triggers for one index.
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE FUNCTION same(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE via_index text; via_heap text;
BEGIN
	SET LOCAL enable_seqscan = off; SET LOCAL enable_indexscan = off; SET LOCAL enable_bitmapscan = on;
	EXECUTE format('SELECT coalesce(string_agg(r::text, '','' ORDER BY r::text), '''') FROM (%s) r', q) INTO via_index;
	SET LOCAL enable_seqscan = on; SET LOCAL enable_bitmapscan = off;
	EXECUTE format('SELECT coalesce(string_agg(r::text, '','' ORDER BY r::text), '''') FROM (%s) r', q) INTO via_heap;
	RETURN CASE WHEN via_index = via_heap THEN 'same' ELSE 'DIFFERENT' END;
END $$;

SET sift.test_create_format1 = on;
CREATE TABLE tc (id int PRIMARY KEY, g int, v int);
CREATE TABLE tk (id int PRIMARY KEY, g int, v int);
INSERT INTO tc SELECT i, i % 11, i % 97 FROM generate_series(1, 5000) i;
INSERT INTO tk SELECT i, i % 11, i % 97 FROM generate_series(1, 5000) i;
CREATE INDEX tc_idx ON tc USING sift_col (id, g, v) WITH (track_changes = 'ctid');
CREATE INDEX tk_idx ON tk USING sift_col (id, g, v) WITH (track_changes = 'id');
SELECT r::text, f.major || '.' || f.minor AS format FROM unnest(ARRAY['tc_idx', 'tk_idx']::regclass[]) r, LATERAL sift.index_format(r) f ORDER BY 1;

SET sift.test_create_format1 = off;
REINDEX INDEX CONCURRENTLY tc_idx;
REINDEX INDEX CONCURRENTLY tk_idx;
SELECT r::text, f.major || '.' || f.minor AS format FROM unnest(ARRAY['tc_idx', 'tk_idx']::regclass[]) r, LATERAL sift.index_format(r) f ORDER BY 1;
CREATE VIEW heard AS SELECT tgrelid::regclass::text AS "table", count(*) AS triggers, bool_and(tgtype & 1 = 1) AS per_row, bool_or(tgtype & 24 = 24) AS both_events
	FROM pg_trigger WHERE tgfoid = 'sift.col_track_old_rows'::regproc AND tgrelid IN ('tc'::regclass, 'tk'::regclass) GROUP BY 1 ORDER BY 1;
SELECT * FROM heard;
CREATE EXTENSION pg_sift_test;
SELECT sift._test_f2_track_seal_step('tc_idx', true, NULL) AS tc_rearm, sift._test_f2_track_seal_step('tk_idx', true, NULL) AS tk_rearm;
SELECT * FROM heard;
SELECT sift._test_f2_track_seal_step('tc_idx', true, NULL) AS tc_seal, sift._test_f2_track_seal_step('tk_idx', true, NULL) AS tk_seal;
SELECT * FROM heard;

UPDATE tc SET v = v + 1 WHERE id % 10 = 0;
UPDATE tk SET v = v + 1 WHERE id % 10 = 0;
DELETE FROM tc WHERE id % 29 = 0;
DELETE FROM tk WHERE id % 29 = 0;
INSERT INTO tc SELECT i, i % 11, i % 97 FROM generate_series(5001, 5200) i;
INSERT INTO tk SELECT i, i % 11, i % 97 FROM generate_series(5001, 5200) i;
SELECT count(*) FROM tc;
SELECT count(*) FROM tk;
SELECT same('SELECT id, v FROM tc WHERE g = 3 AND v > 40') AS tc_same, same('SELECT id, v FROM tk WHERE g = 3 AND v > 40') AS tk_same;
VACUUM tc, tk;
SELECT same('SELECT id, v FROM tc WHERE g = 3 AND v > 40') AS tc_same, same('SELECT id, v FROM tk WHERE g = 3 AND v > 40') AS tk_same;

SELECT relation::text, format, state, health FROM sift.indexes WHERE relation IN ('tc_idx'::regclass, 'tk_idx'::regclass) ORDER BY 1;
SELECT count(*) AS errors FROM sift.health() WHERE severity = 'error';
SELECT relation::text, failures FROM sift.workers WHERE relation IN ('tc_idx'::regclass, 'tk_idx'::regclass) ORDER BY 1;
DROP VIEW heard;
DROP TABLE tc, tk;
DROP FUNCTION same(text);
DROP EXTENSION pg_sift_test;
