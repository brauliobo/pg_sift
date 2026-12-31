-- count(DISTINCT text) reads only the dictionaries of a part, until an UPDATE keeps new values of that column as column changes of the index: from then on the rows are read.
-- Changes of another column leave the shortcut in place.
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET enable_seqscan = off;

CREATE TABLE pdc (id int NOT NULL, a int, tag text, b int, c int, grp text) WITH (autovacuum_enabled = false);
INSERT INTO pdc SELECT g, g % 7, repeat('k', 40) || '_' || g % 30, g % 11, g % 13, repeat('g', 40) || '_' || g % 5 FROM generate_series(1, 20480) g;
VACUUM (FREEZE, ANALYZE) pdc;
CREATE INDEX pdc_idx ON pdc USING sift_col (id, a, tag, b, c, grp) WITH (key_order = 'id');

CREATE FUNCTION pdc_check(col text) RETURNS TABLE (sift bigint, postgres bigint, reads_rows bool) LANGUAGE plpgsql AS $$
DECLARE
	q text := format('SELECT count(DISTINCT %I) FROM pdc', col);
	plan jsonb;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE q INTO sift;
	EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO plan;
	ASSERT plan->0->'Plan'->>'Custom Plan Provider' = 'Sift Aggregate';
	reads_rows := COALESCE((plan->0->'Plan'->'Sift'->'Granules'->>'Scanned')::int, 0) > 0;
	SET LOCAL sift.enable_agg = off;
	EXECUTE q INTO postgres;
	RETURN NEXT;
END $$;

SELECT col, c.* FROM (VALUES ('tag'), ('grp')) v(col), pdc_check(col) c;
UPDATE pdc SET tag = 'new_' || id % 3 WHERE id BETWEEN 100 AND 110;
SELECT bytes > 0 AS column_changes FROM sift.index_size_breakdown('pdc_idx') WHERE category = 'col_delta';
SELECT col, c.* FROM (VALUES ('tag'), ('grp')) v(col), pdc_check(col) c;
VACUUM pdc;
SELECT col, c.* FROM (VALUES ('tag'), ('grp')) v(col), pdc_check(col) c;
UPDATE pdc SET grp = NULL WHERE grp = repeat('g', 40) || '_1' AND id < 60;
UPDATE pdc SET grp = 'other' WHERE id = 7;
SELECT col, c.* FROM (VALUES ('tag'), ('grp')) v(col), pdc_check(col) c;

DROP TABLE pdc;
DROP FUNCTION pdc_check(text);
DROP EXTENSION pg_sift_test, pg_sift;
