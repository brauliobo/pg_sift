SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET enable_bitmapscan = off;

CREATE TABLE prune_col (id int, a int, b int, s text, ts timestamp, tag text, doc jsonb, c int);
CREATE TABLE prune_table (LIKE prune_col) USING sift_table;
INSERT INTO prune_col
SELECT i, 1, CASE WHEN i = 1 THEN 0 ELSE 1 END, CASE WHEN i = 1 THEN 'bad' ELSE '1' END,
       timestamp '2025-01-01', 'keep', '{"k":"v1"}', 1
FROM generate_series(1, 131072) i; -- 16 granules so F1/F2 granule pruning activates
INSERT INTO prune_table SELECT * FROM prune_col;
CREATE INDEX prune_idx ON prune_col USING sift_col (id, a, b, s, ts, tag, doc, c) WITH (paths = 'doc.k astext');
VACUUM (FREEZE, ANALYZE) prune_col, prune_table;

CREATE FUNCTION pg_temp.run_prune(q text, enabled bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE n bigint;
BEGIN
	PERFORM set_config('sift.enable_agg', enabled::text, true);
	EXECUTE q INTO n;
	RETURN n::text;
EXCEPTION WHEN division_by_zero OR invalid_text_representation THEN
	RETURN SQLSTATE;
END $$;

CREATE FUNCTION pg_temp.sift_prune_plan(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE line text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF line LIKE 'Custom Scan (Sift Aggregate)%' THEN
			RETURN true;
		END IF;
	END LOOP;
	RETURN false;
END $$;

\pset format unaligned
-- The addition in the safe-prefix case makes PostgreSQL evaluate lower(tag) before division.
SELECT am, label, pg_temp.sift_prune_plan(q) AS sift_plan,
       pg_temp.run_prune(q, false) AS pg_result, pg_temp.run_prune(q, true) AS sift_result
FROM (VALUES
	(1, 'calendar', $$a / b > 0 AND extract(month FROM ts) = 12$$, ARRAY['col', 'table']),
	(2, 'lower', $$a / b > 0 AND lower(tag) = 'nomatch'$$, ARRAY['col', 'table']),
	(3, 'json division', $$a / b > 0 AND (doc->>'k') = 'nomatch'$$, ARRAY['col']),
	(4, 'json bool cast', $$s::bool AND (doc->>'k') = 'nomatch'$$, ARRAY['col']),
	(5, 'in list', $$a / b > 0 AND tag IN ('n1','n2','n3','n4','n5','n6','n7','n8','n9','n10')$$, ARRAY['table']),
	(6, 'or ranges', $$a / b > 0 AND ((c >= 991 AND c <= 992) OR (c >= 993 AND c <= 994))$$, ARRAY['col', 'table']),
	(7, 'multiple raises', $$a / b > 0 AND (s || '')::int > 0 AND lower(tag) = 'nomatch'$$, ARRAY['col', 'table']),
	(8, 'safe prefix', $$lower(tag) = 'nomatch' AND a / b + 0 > 0$$, ARRAY['col', 'table'])
) cases(n, label, predicate, methods),
LATERAL unnest(methods) am,
LATERAL (SELECT format('SELECT count(*) FROM %I WHERE %s', 'prune_' || am, predicate) AS q) stmt
ORDER BY n, am;

DROP TABLE prune_col, prune_table;
