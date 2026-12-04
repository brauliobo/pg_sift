-- A jsonpath filter that negates a comparison on a member of an array of objects holds for a JSON null the way PostgreSQL compares it: null against a number is false for = < <= > >=
-- and true for !=, so a negation of the first five holds and one of != does not. Sift Aggregate answers each from the kinds of the shredded element leaf, as the heap's jsonb does.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 10000;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE TABLE jn (id int, doc jsonb) WITH (autovacuum_enabled = false);
INSERT INTO jn SELECT g, jsonb_build_array((ARRAY['{"x": null}', '{"x": 5}', '{"x": 15}', '{"y": 1}'])[1 + g % 4]::jsonb, (ARRAY['{"x": 5}', '{"y": 1}', '{"x": null}'])[1 + g % 3]::jsonb)
	FROM generate_series(1, 4000) g;
CREATE INDEX jn_col ON jn USING sift_col (id, doc) WITH (paths = 'doc[]{x int4}');
VACUUM ANALYZE jn;
RESET client_min_messages;
CREATE FUNCTION jn_count(op text, push bool) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	PERFORM set_config('sift.enable_agg', push::text, true);
	EXECUTE format('SELECT count(*) FROM jn WHERE doc @? %L', format('$[*] ? (!(@.x %s 10))', op)) INTO n;
	RETURN n;
END $$;
EXPLAIN (COSTS OFF) SELECT count(*) FROM jn WHERE doc @? '$[*] ? (!(@.x < 10))';
EXPLAIN (COSTS OFF) SELECT count(*) FROM jn WHERE doc @? '$[*] ? (!(@.x != 10))';
SELECT op, jn_count(op, false) AS heap, jn_count(op, true) AS sift FROM unnest(ARRAY['<', '<=', '>', '>=', '==', '!=']) op;
DROP FUNCTION jn_count(text, bool);
DROP TABLE jn;
