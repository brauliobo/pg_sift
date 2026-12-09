-- A derived preaggregate index (sift_preagg) of a sift_table answers GROUP BY a constant as PostgreSQL does: the groups of the rows that pass, and so no row when none passes; a global aggregate
-- still has its one row. The derived index is named in EXPLAIN, and each answer is compared with the one of the heap.
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE TABLE pc (k int, v int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO pc SELECT CASE WHEN g = 1 THEN -2 ELSE g % 10 END, CASE WHEN g = 1 THEN 0 ELSE g END FROM generate_series(1, 50000) g;
VACUUM pc;
CREATE INDEX pc_by_k ON pc USING sift_preagg (k) INCLUDE (v) WITH (measures = 'count(*), sum(v)', granularity = 'granule');
VACUUM ANALYZE pc;
CREATE TABLE ph AS SELECT * FROM pc;
RESET client_min_messages;
CREATE FUNCTION pc_plan(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text; out text := '';
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF, ANALYZE, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		IF l ~ 'Sift Aggregate|Derived Index: |answered from stored aggregates' THEN
			out := out || regexp_replace(l, '\s*\(actual rows=([0-9]+)(\.[0-9]+)? loops=[0-9]+\)', ' rows=\1') || E'\n';
		END IF;
	END LOOP;
	RETURN out;
END $$;
SELECT pc_plan($$SELECT count(*), sum(v) FROM pc WHERE k = -1 GROUP BY 'all'::text$$);
SELECT count(*), sum(v) FROM pc WHERE k = -1 GROUP BY 'all'::text;
SELECT count(*), sum(v) FROM ph WHERE k = -1 GROUP BY 'all'::text;
SELECT count(*), sum(v) FROM pc WHERE k = 3 GROUP BY 'all'::text;
SELECT count(*), sum(v) FROM ph WHERE k = 3 GROUP BY 'all'::text;
SELECT count(*), sum(v) FROM pc WHERE k = -1;
SELECT count(*), sum(v) FROM ph WHERE k = -1;
DROP FUNCTION pc_plan(text);
DROP TABLE pc, ph;
