-- A cleanup that cannot be registered fails its statement: nothing is taken that would never be given back, and no cache keeps memory that is gone.
SET client_min_messages = error;
DROP SCHEMA IF EXISTS reset_cleanup_error CASCADE;
CREATE SCHEMA reset_cleanup_error;
SET search_path = reset_cleanup_error, public;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.test_limits = 'f2_granule_rows=512';
CREATE TABLE facts (id int PRIMARY KEY, grp int, d date, v int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, i % 7, date '2020-01-01' + i % 90, i % 101 FROM generate_series(1, 5000) i;
VACUUM (FREEZE, ANALYZE) facts;
CREATE TABLE links (m int NOT NULL, k int NOT NULL, active bool NOT NULL);
CREATE UNIQUE INDEX direct ON links (m, k) WHERE active;
INSERT INTO links SELECT m, (m - 1) / 256, true FROM generate_series(1, 1024) m;
CREATE TABLE members AS SELECT i id, i m, date '2025-01-01' + i % 31 AS day, i % 5 kind, i % 17 x FROM generate_series(1, 1024) i;
VACUUM (FREEZE, ANALYZE) links;
VACUUM (FREEZE, ANALYZE) members;
SET sift.async_maintenance = off;
CREATE INDEX members_base ON members USING sift_col (id, m, day, kind, x) WITH (key_order = 'm,day', preagg = 'off', track_changes = 'ctid');
-- Fails the first registration of the statement, then the second, until none is left to fail. ignored: the failures that no error reported.
CREATE FUNCTION sweep(statement text, undo text DEFAULT 'SELECT 1', most int DEFAULT 150, OUT failed bool, OUT ignored int[]) LANGUAGE plpgsql AS $$
BEGIN
	failed := false;
	FOR n IN 1..most LOOP
		BEGIN
			PERFORM set_config('sift.test_fail_on_reset', n::text, false);
			EXECUTE statement;
			EXIT WHEN current_setting('sift.test_fail_on_reset')::int > 0;
			ignored := ignored || n;
			EXECUTE undo;
		EXCEPTION WHEN out_of_memory THEN
			failed := true;
		END;
	END LOOP;
	PERFORM set_config('sift.test_fail_on_reset', '0', false);
END $$;
SELECT 'delete' AS statement, * FROM sweep('DELETE FROM facts WHERE id % 50 = 0', 'INSERT INTO facts SELECT i, i % 7, date ''2020-01-01'' + i % 90, i % 101 FROM generate_series(50, 5000, 50) i')
UNION ALL SELECT 'update', * FROM sweep('UPDATE facts SET v = v + 1 WHERE id % 40 = 0')
UNION ALL SELECT 'row locks', * FROM sweep('SELECT count(*) FROM (SELECT id FROM facts WHERE id % 30 = 0 FOR UPDATE) x')
UNION ALL SELECT 'read', * FROM sweep('SELECT count(*), sum(v) FROM facts WHERE v > 3');
SELECT 'summary build' AS statement, * FROM sweep('CREATE INDEX members_rollup ON members USING sift_scope (m, day) WITH (pairs = ''links(m,k) using direct'', dims = ''kind'', measures = ''x'', refresh = ''manual'')', 'DROP INDEX members_rollup');
SELECT count(*), count(DISTINCT id), sum(v) > 0 AS sums FROM facts;
DROP SCHEMA reset_cleanup_error CASCADE;
