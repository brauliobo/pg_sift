-- Every value of a text column that is partly NULL is found through the point directories of an index that parallel workers built in ranges: the lookups give the rows that a sequential scan gives.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET min_parallel_table_scan_size = 0;
SET max_parallel_maintenance_workers = 2;
SET maintenance_work_mem = '10MB';
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE items (id int NOT NULL, code text) WITH (autovacuum_enabled = false, parallel_workers = 2);
INSERT INTO items SELECT i, CASE WHEN i % 4 > 0 THEN 'code-' || md5(i::text) END FROM generate_series(1, 110000) i ORDER BY hashint4(i); -- 110000 rows with this maintenance_work_mem: the workers build the index in several ranges.
VACUUM (FREEZE, ANALYZE) items;
CREATE TABLE scanned AS SELECT id, code FROM items WHERE code IS NOT NULL;
CREATE TABLE found (id int, code text);

CREATE FUNCTION look_up_every_value() RETURNS void LANGUAGE plpgsql AS $$
DECLARE wanted text[];
BEGIN
	TRUNCATE found;
	FOR wanted IN SELECT array_agg(code) FROM scanned GROUP BY id / 500 LOOP
		EXECUTE format('INSERT INTO found SELECT id, code FROM items WHERE code = ANY (%L::text[])', wanted);
	END LOOP;
END $$;
CREATE VIEW compared AS
SELECT (SELECT count(*) FROM (TABLE scanned EXCEPT ALL TABLE found) m) AS missing, (SELECT count(*) FROM (TABLE found EXCEPT ALL TABLE scanned) x) AS extra,
	(SELECT count(*) FROM found) AS found;

-- the workers sample the distinct values, so how they share the table decides whether they estimate the 25% that a point directory needs: here 1% is enough. They sample the NULLs too: a quarter is far from the half that rules a directory out
SET sift.test_limits = 'point_distinct_pct=1';
CREATE INDEX items_idx ON items USING sift_col (id, code) WITH (key_order = 'id');
SELECT partitions > 1 AS has_ranges FROM sift._test_build_stats();
SELECT EXISTS (SELECT FROM sift.index_choices('items_idx') WHERE choice = 'point_directory') AS has_directory;
SET enable_seqscan = off;
SELECT look_up_every_value();
RESET enable_seqscan;
TABLE compared;

DROP VIEW compared;
DROP FUNCTION look_up_every_value();
DROP TABLE scanned, found, items;
DROP EXTENSION pg_sift_test, pg_sift CASCADE;
