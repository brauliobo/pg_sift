-- SUM and AVG of float8 and float4 by a scope give the bits the heap gives. Of two distinct NaNs the heap's sum and avg keep the first or the last of
-- the rows (each server build picks its own), an order the cubes do not keep, so a measure that holds NaNs of distinct bits is answered by the join;
-- a measure whose NaNs are all one NaN is answered by the stored summary.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;
CREATE TABLE sn_pairs (member_id int NOT NULL, key_id int NOT NULL, PRIMARY KEY (key_id, member_id)) WITH (autovacuum_enabled = false);
INSERT INTO sn_pairs SELECT m, 1 + m % 4 FROM generate_series(1, 40) m;
CREATE TABLE snh (id int NOT NULL, member_id int NOT NULL, at date NOT NULL, x float8 NOT NULL, y float4 NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO snh SELECT g, 1 + g % 40, DATE '2025-01-01' + g % 90,
	CASE WHEN g % 7 = 0 THEN '-NaN'::float8 WHEN g % 11 = 0 THEN 'NaN' ELSE g END,
	CASE WHEN g % 7 = 0 THEN '-NaN'::float4 WHEN g % 11 = 0 THEN 'NaN' ELSE g END FROM generate_series(1, 6000) g;
CREATE TABLE suh (LIKE snh) WITH (autovacuum_enabled = false);
INSERT INTO suh SELECT id, member_id, at, CASE WHEN x = 'NaN' THEN '-NaN' ELSE x END, CASE WHEN y = 'NaN' THEN '-NaN' ELSE y END FROM snh ORDER BY id;
CREATE TABLE sn (LIKE snh) WITH (autovacuum_enabled = false);
INSERT INTO sn SELECT * FROM snh ORDER BY id;
CREATE TABLE su (LIKE snh) WITH (autovacuum_enabled = false);
INSERT INTO su SELECT * FROM suh ORDER BY id;
CREATE INDEX ON sn USING sift_col (id, member_id, at, x, y) WITH (scope = 'key_id: member_id -> sn_pairs(member_id, key_id)');
CREATE INDEX ON su USING sift_col (id, member_id, at, x, y) WITH (scope = 'key_id: member_id -> sn_pairs(member_id, key_id)');
VACUUM ANALYZE sn, su, snh, suh, sn_pairs;
RESET client_min_messages;
CREATE FUNCTION nan_query(t text) RETURNS text LANGUAGE sql AS $$
	SELECT format('SELECT p.key_id, date_trunc(''month'', f.at::timestamp) m, float8send(sum(f.x)) || float8send(avg(f.x)) || float8send(avg(f.y)) || float4send(sum(f.y))
		FROM %I f JOIN sn_pairs p ON p.member_id = f.member_id WHERE p.key_id IN (2, 3) GROUP BY 1, 2', t) $$;
CREATE FUNCTION nan_bits(t text) RETURNS TABLE (key_id int, m timestamp, bits bytea) LANGUAGE plpgsql AS $$
BEGIN
	RETURN QUERY EXECUTE nan_query(t);
END $$;
CREATE FUNCTION scope_source(t text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS off, TIMING off, SUMMARY off, BUFFERS off) ' || nan_query(t) LOOP
		IF l ~ 'Scope Source:' THEN RETURN btrim(l); END IF;
	END LOOP;
	RETURN NULL;
END $$;
SELECT t, (SELECT count(*) FROM (SELECT * FROM nan_bits(t) EXCEPT SELECT * FROM nan_bits(h)) d) AS differ, scope_source(t)
FROM (VALUES ('sn', 'snh'), ('su', 'suh')) AS rels(t, h) ORDER BY t;
DROP FUNCTION scope_source(text), nan_bits(text), nan_query(text);
DROP TABLE sn, su, snh, suh, sn_pairs;
