-- A SeqScan of a Format 2.0 sift_table makes no slot for a row whose stored integer or float value a qual refuses: the rows of an UPDATE, a DELETE and a SELECT are those of a heap twin,
-- with column deltas over the qual's column, NULLs, a NaN of a float and of a numeric, and a column added after the parts were written; the scan of one key removes no row by its Filter.
CREATE EXTENSION IF NOT EXISTS pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.enable_agg = off;
SET sift.enable_scan = off;

CREATE TABLE sf (id int, a int, f float8, m numeric(10, 2), n int, t text) USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE sh (LIKE sf);
INSERT INTO sf SELECT i, i % 100, (i % 50)::float8, (i % 40) / 4.0, CASE WHEN i % 9 = 0 THEN NULL ELSE i % 7 END, 't' || i % 30 FROM generate_series(1, 40000) i;
INSERT INTO sh SELECT * FROM sf;
VACUUM sf;
UPDATE sf SET f = 'NaN', m = 'NaN' WHERE id % 1001 = 0;
UPDATE sh SET f = 'NaN', m = 'NaN' WHERE id % 1001 = 0;
UPDATE sf SET a = a + 1000 WHERE id % 97 = 0;
UPDATE sh SET a = a + 1000 WHERE id % 97 = 0;
ALTER TABLE sf ADD COLUMN w int DEFAULT 5;
ALTER TABLE sh ADD COLUMN w int DEFAULT 5;
INSERT INTO sf SELECT i, i % 100, 1, 1, 1, 'x', i % 3 FROM generate_series(40001, 41000) i;
INSERT INTO sh SELECT i, i % 100, 1, 1, 1, 'x', i % 3 FROM generate_series(40001, 41000) i;

CREATE FUNCTION same(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE x text; y text;
BEGIN
	EXECUTE format('SELECT count(*) || '':'' || coalesce(sum(id), 0) FROM sf WHERE %s', q) INTO x;
	EXECUTE format('SELECT count(*) || '':'' || coalesce(sum(id), 0) FROM sh WHERE %s', q) INTO y;
	RETURN x = y;
END $$;

SELECT q, same(q) FROM (VALUES ('id = 777'), ('id BETWEEN 1000 AND 1999'), ('id <> 5 AND id < 100'), ('a = 1003'), ('a IN (3, 1003, 1050)'), ('a >= 1000'),
	('f > 40'), ('f = ''NaN'''), ('m > 9'), ('m = ''NaN'''), ('n IS NULL'), ('n < 3'), ('n IS NOT NULL AND n >= 6'), ('w = 5'), ('w = 1'), ('w > 1 AND id > 40500')) v(q) ORDER BY q;

UPDATE sf SET a = -1 WHERE id = 4242;
UPDATE sh SET a = -1 WHERE id = 4242;
DELETE FROM sf WHERE id BETWEEN 30001 AND 30199;
DELETE FROM sh WHERE id BETWEEN 30001 AND 30199;
UPDATE sf SET t = 'u' WHERE a = 1003;
UPDATE sh SET t = 'u' WHERE a = 1003;
SELECT count(*) AS rows, (SELECT count(*) FROM (TABLE sf EXCEPT ALL TABLE sh) d) AS only_sift, (SELECT count(*) FROM (TABLE sh EXCEPT ALL TABLE sf) d) AS only_heap FROM sf;

-- the scan of one key gets the one row from the scan: the Filter removes none
CREATE FUNCTION filter_removes(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		IF l LIKE '%Rows Removed by Filter%' THEN RETURN true; END IF;
	END LOOP;
	RETURN false;
END $$;
SELECT NOT filter_removes('SELECT * FROM sf WHERE id = 777') AS select_no_slot_dropped, NOT filter_removes('UPDATE sf SET a = a + 1 WHERE id = 778') AS update_no_slot_dropped;

DROP TABLE sf, sh;
DROP FUNCTION same(text), filter_removes(text);
DROP EXTENSION pg_sift;
