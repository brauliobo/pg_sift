-- A Format 1 sift_table whose JSONB documents an aggregate fetches row by row: a read of a leaf that fails half way (a cancel) leaves the
-- cached fetch scan of the session as it was, so the next statements answer what the heap does instead of reading a vector that was never filled
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET cpu_tuple_cost = 0.5;
SET sift.test_create_format1 = on;
CREATE TABLE rr (id int8 PRIMARY KEY, grp int, doc jsonb) USING sift_table;
CREATE TABLE rr_heap (id int8 PRIMARY KEY, grp int, doc jsonb);
INSERT INTO rr SELECT g, g % 16, jsonb_build_object('n', g % 50, 's', 'v' || g % 9) FROM generate_series(1, 2048) g;
INSERT INTO rr_heap SELECT * FROM rr;
SELECT sift.table_maintain('rr') IS NOT NULL AS maintained;
ANALYZE rr, rr_heap;
EXPLAIN (COSTS OFF) SELECT doc->>'s', count(*), sum(length(doc::text)) FROM rr GROUP BY 1;
CREATE FUNCTION rr_diff() RETURNS bigint LANGUAGE sql AS $$
	SELECT count(*) FROM ((SELECT doc->>'s' AS s, count(*) AS n, sum(length(doc::text)) AS len FROM rr GROUP BY 1
		EXCEPT SELECT doc->>'s', count(*), sum(length(doc::text)) FROM rr_heap GROUP BY 1)
		UNION ALL (SELECT doc->>'s', count(*), sum(length(doc::text)) FROM rr_heap GROUP BY 1
		EXCEPT SELECT doc->>'s', count(*), sum(length(doc::text)) FROM rr GROUP BY 1)) d
$$;
-- every read of the first statements fails once in turn; each statement after a failure answers like the heap
CREATE TABLE rr_runs (fail_at int, failed bool, diff bigint);
DO $$
BEGIN
	FOR n IN 1..24 LOOP
		DECLARE
			failed bool := false;
		BEGIN
			PERFORM set_config('sift.test_col_read_fail', n::text, false);
			BEGIN
				PERFORM doc->>'s', count(*), sum(length(doc::text)) FROM rr GROUP BY 1;
			EXCEPTION WHEN query_canceled THEN
				failed := true;
			END;
			PERFORM set_config('sift.test_col_read_fail', '0', false);
			INSERT INTO rr_runs SELECT n, failed, rr_diff();
		END;
	END LOOP;
END $$;
SELECT count(*) FILTER (WHERE failed) > 0 AS reads_failed, sum(diff) AS mismatches FROM rr_runs;
DROP FUNCTION rr_diff();
DROP TABLE rr, rr_heap, rr_runs;
