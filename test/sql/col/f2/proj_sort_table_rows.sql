-- An ordered projection can return cells directly from a visible sift_table part or from an all-visible heap page.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE TABLE st (k int, v int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO st SELECT g, g * 10 FROM generate_series(1, 5000) g;
VACUUM ANALYZE st;
CREATE INDEX st_by_k ON st USING sift_proj (k);
ANALYZE st;
CREATE TABLE sh (k int, v int) WITH (autovacuum_enabled = false);
INSERT INTO sh SELECT g, g * 10 FROM generate_series(1, 5000) g;
CREATE INDEX sh_col ON sh USING sift_col (k, v);
VACUUM ANALYZE sh;
CREATE INDEX sh_by_k ON sh USING sift_proj (k) WITH (base = 'sh_col');
ANALYZE sh;
RESET client_min_messages;
EXPLAIN (VERBOSE, COSTS OFF) SELECT k, v FROM st ORDER BY k LIMIT 5;
SELECT k, v FROM st ORDER BY k LIMIT 5;
DELETE FROM st WHERE k IN (2, 4);
SELECT k, v FROM st ORDER BY k LIMIT 5;
EXPLAIN (VERBOSE, COSTS OFF) SELECT k, v FROM sh ORDER BY k LIMIT 5;
SELECT k, v FROM sh ORDER BY k LIMIT 5;
-- A rollback closes a cursor over a projection that still holds rows.
BEGIN;
DECLARE st_c CURSOR FOR SELECT k, v FROM st ORDER BY k LIMIT 1000;
DECLARE sh_c CURSOR FOR SELECT k, v FROM sh ORDER BY k LIMIT 1000;
FETCH 2 FROM st_c;
FETCH 2 FROM sh_c;
ROLLBACK;
DROP TABLE st, sh;
-- A partial sort projection (ORDER BY .. WHERE) that holds every row of its WHERE is priced by the rows the scan reads from the table besides it, none here, not by the rows of
-- the table it leaves out by its WHERE: it costs far less than a pass over the table and serves the statement.
SET client_min_messages = warning;
CREATE TABLE sp (k int, g int, v int) USING sift_table WITH (autovacuum_enabled = false);
-- 100,000 rows of which the projection holds 1,000: a pass over the table must cost far more than the projection scan
INSERT INTO sp SELECT i, i % 100, i * 10 FROM generate_series(1, 100000) i;
VACUUM sp;
CREATE INDEX sp_g0 ON sp USING sift_proj (k) WHERE g = 0;
VACUUM ANALYZE sp;
RESET client_min_messages;
CREATE FUNCTION sp_plan(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; proj text := 'none'; cost float8;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN ' || q LOOP
		IF l ~ 'Sift Projection Scan' THEN
			cost := substring(l from '\.\.([0-9.]+) rows=')::float8;
		ELSIF l ~ 'Projection: ' THEN
			proj := substring(l from 'Projection: ([^[:space:]]+)');
		END IF;
	END LOOP;
	RETURN proj || CASE WHEN cost < 0.5 * (SELECT reltuples FROM pg_class WHERE relname = 'sp') * current_setting('cpu_tuple_cost')::float8 THEN ', below a pass over the table'
		ELSE ', cost ' || cost END;
END $$;
SELECT sp_plan('SELECT k, v FROM sp WHERE g = 0 ORDER BY k LIMIT 5');
SELECT k, v FROM sp WHERE g = 0 ORDER BY k LIMIT 5;
-- A prepared statement plans the partial projection under the snapshot of the transaction when none is active: a generic plan reads the same rows.
SET plan_cache_mode = force_generic_plan;
PREPARE sp_q(int) AS SELECT k, v FROM sp WHERE g = 0 AND k > $1 ORDER BY k LIMIT 3;
EXECUTE sp_q(0);
EXECUTE sp_q(500);
DEALLOCATE sp_q;
RESET plan_cache_mode;
DROP FUNCTION sp_plan(text);
DROP TABLE sp;
