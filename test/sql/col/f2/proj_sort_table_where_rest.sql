-- A sort projection of a sift_table read with a WHERE and a LIMIT, while rows the projection does not hold yet (written after it was built) sort before the rows it holds: the scan
-- of the rest of the table tests the WHERE before the merge counts a row against the LIMIT, so the statement gives the rows that match, as the plan without the projection does.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE TABLE pw (k int, g int, v int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO pw SELECT i, i % 100, i FROM generate_series(1, 20000) i;
VACUUM pw;
SELECT sift.create_projection('pw', 'pw_by_k', 'ORDER BY k');
VACUUM ANALYZE pw;
-- rows outside the projection that sort first and match none of the WHEREs below
INSERT INTO pw SELECT -i, 50, i FROM generate_series(1, 5000) i;
RESET client_min_messages;
SET max_parallel_workers_per_gather = 0;
CREATE FUNCTION pw_same(q text) RETURNS TABLE (node text, result_rows bigint, agree bool) LANGUAGE plpgsql AS $$
DECLARE l text; a text; b text;
BEGIN
	node := 'normal';
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift' THEN node := substring(l from 'Custom Scan \((Sift [^)]+)\)'); END IF;
	END LOOP;
	EXECUTE format('SELECT count(*), md5(string_agg(t::text, %L)) FROM (%s) t', '|', q) INTO result_rows, a;
	EXECUTE format('SELECT md5(string_agg(t::text, %L)) FROM (%s) t', '|', replace(q, 'ORDER BY k', 'ORDER BY k + 0')) INTO b;
	agree := a IS NOT DISTINCT FROM b;
	RETURN NEXT;
END $$;
SELECT * FROM pw_same('SELECT k, v FROM pw WHERE g = 7 ORDER BY k LIMIT 10');
SELECT * FROM pw_same('SELECT k, v FROM pw WHERE g = 7 AND v > 500 ORDER BY k LIMIT 5 OFFSET 2');
SELECT * FROM pw_same('SELECT k, v FROM pw WHERE g IN (3, 9) ORDER BY k LIMIT 10');
-- the rows of the rest that match are merged before the rows of the projection
SELECT * FROM pw_same('SELECT k, v FROM pw WHERE g = 50 ORDER BY k LIMIT 3');
DROP FUNCTION pw_same(text);
DROP TABLE pw;
