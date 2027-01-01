-- A scan of a sift_table tests its predicates on the compressed chunks of a granule. When the read of a chunk fails there (a cancel), the statement fails:
-- it does not go on without the chunk. Every read of the statement fails once in turn; a lost error is a statement that ends well although its read failed.
CREATE EXTENSION pg_sift CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
CREATE TABLE gf (id int, a int, b int, c bigint, t text) USING sift_table WITH (autovacuum_enabled = false);
-- 60000 rows: the scan reads several granules, each of which can fail.
INSERT INTO gf SELECT g, abs(hashint4(g)) % 1000, abs(hashint4(-g)) % 1000, hashint8extended(g, 0), 't' || abs(hashint4(g + 7)) % 5000 FROM generate_series(1, 60000) g;
VACUUM (FREEZE, ANALYZE) gf;

CREATE FUNCTION pg_temp.read_errors(stmt text, OUT failed int, OUT lost int) LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	failed := 0; lost := 0;
	FOR n IN 1..60 LOOP
		PERFORM set_config('sift.test_col_read_fail', n::text, false);
		BEGIN
			EXECUTE stmt INTO r;
			EXIT WHEN current_setting('sift.test_col_read_fail')::int > 0;
			lost := lost + 1;
		EXCEPTION WHEN query_canceled THEN
			failed := failed + 1;
		END;
	END LOOP;
	PERFORM set_config('sift.test_col_read_fail', '0', false);
END $$;

SELECT qual, e.failed > 0 AS reads_failed, e.lost
FROM (VALUES ('a < 300 AND b < 300'), ('b = 7 AND t = ''t11'''), ('a IN (1, 5, 9) AND b > 500')) q(qual),
	LATERAL pg_temp.read_errors(format('SELECT count(*) || '' '' || sum(c) FROM gf WHERE %s', qual)) e
ORDER BY qual;

DROP TABLE gf;
DROP EXTENSION pg_sift;
