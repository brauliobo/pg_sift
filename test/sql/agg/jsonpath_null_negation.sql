-- A jsonpath filter that negates a comparison holds for a JSON null the way PostgreSQL compares it: null against a number is false for = < <= > >= and true for !=, so a negation
-- of the first five holds and one of != does not. Sift Aggregate answers each from the kind of the shredded value, as the heap's jsonb does.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE TABLE jh (id int, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO jh SELECT g, CASE g % 4 WHEN 0 THEN '{"x": null}' WHEN 1 THEN '{"x": 5}' WHEN 2 THEN '{"x": 15}' ELSE '{"y": 1}' END::jsonb FROM generate_series(1, 4000) g;
CREATE TABLE jt (LIKE jh) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO jt SELECT * FROM jh;
ANALYZE jh;
ANALYZE jt;
RESET client_min_messages;
CREATE FUNCTION jn_count(t text, op text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	EXECUTE format('SELECT count(*) FROM %I WHERE doc @? %L', t, format('$ ? (!(@.x %s 10))', op)) INTO n;
	RETURN n;
END $$;
EXPLAIN (COSTS OFF) SELECT count(*) FROM jt WHERE doc @? '$ ? (!(@.x < 10))';
EXPLAIN (COSTS OFF) SELECT count(*) FROM jt WHERE doc @? '$ ? (!(@.x != 10))';
SELECT op, jn_count('jh', op) AS heap, jn_count('jt', op) AS sift FROM unnest(ARRAY['<', '<=', '>', '>=', '==', '!=']) op;
DROP FUNCTION jn_count(text, text);
DROP TABLE jh, jt;
