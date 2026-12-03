-- Sift Hybrid Scan and Sift Hybrid Aggregate on a sift_table run again for each row of an outer query: the quals the store decides are compiled once, in the context of the query,
-- and kept for every rescan (a rescan resets the context of the scan). Every answer is the one of the same query that the hybrid node refuses (a volatile qual is added).
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE TABLE hr (id int PRIMARY KEY, tenant int NOT NULL, category int NOT NULL, body text NOT NULL) USING sift_table;
INSERT INTO hr SELECT i, 1 + i % 40, 1 + i % 20, concat_ws(' ', CASE WHEN i % 2 = 0 THEN 'common' END, CASE WHEN i % 7 = 0 THEN 'seven' END, 'tok' || i % 11)
FROM generate_series(1, 20000) i;
CREATE INDEX hr_text ON hr USING sift (body);
ANALYZE hr;
RESET client_min_messages;
SET effective_cache_size = '8kB';
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET max_parallel_workers_per_gather = 0;
-- PostgreSQL 19 names a sub-plan after its kind (SubPlan expr_1): the plans read its number alone
CREATE FUNCTION hr_plan(q text) RETURNS TABLE ("QUERY PLAN" text) LANGUAGE plpgsql AS $$
BEGIN
	RETURN QUERY EXECUTE 'EXPLAIN (COSTS OFF) ' || q;
END $$;

SELECT regexp_replace("QUERY PLAN", 'SubPlan (expr_)?(\d+)', 'SubPlan \2') AS "QUERY PLAN" FROM hr_plan($q$
SELECT t, (SELECT count(*) FROM (SELECT id FROM hr WHERE body @@> 'seven' OR tenant = 5 OFFSET 0) s WHERE s.id % 500 = t) FROM generate_series(1, 4) t$q$);
SELECT t, (SELECT count(*) FROM (SELECT id FROM hr WHERE body @@> 'seven' OR tenant = 5 OFFSET 0) s WHERE s.id % 500 = t) AS n,
	(SELECT count(*) FROM (SELECT id FROM hr WHERE (body @@> 'seven' OR tenant = 5) AND random() >= 0 OFFSET 0) s WHERE s.id % 500 = t) AS want
FROM generate_series(1, 4) t;

SELECT regexp_replace("QUERY PLAN", 'SubPlan (expr_)?(\d+)', 'SubPlan \2') AS "QUERY PLAN" FROM hr_plan($q$
SELECT t, (SELECT c FROM (SELECT category, count(*) c FROM hr WHERE (body @@> 'seven' OR tenant < 4) GROUP BY category OFFSET 0) s WHERE category = t) FROM generate_series(1, 4) t$q$);
SELECT t, (SELECT c FROM (SELECT category, count(*) c FROM hr WHERE (body @@> 'seven' OR tenant < 4) GROUP BY category OFFSET 0) s WHERE category = t) AS n,
	(SELECT c FROM (SELECT category, count(*) c FROM hr WHERE (body @@> 'seven' OR tenant < 4) AND random() >= 0 GROUP BY category OFFSET 0) s WHERE category = t) AS want
FROM generate_series(1, 4) t;

-- a cursor that goes back runs the scan again from the start
BEGIN;
DECLARE hc SCROLL CURSOR FOR SELECT category, count(*) FROM hr WHERE (body @@> 'seven' OR tenant < 4) GROUP BY category ORDER BY category LIMIT 3;
FETCH ALL FROM hc;
MOVE ABSOLUTE 0 IN hc;
FETCH ALL FROM hc;
COMMIT;
DROP TABLE hr;
DROP FUNCTION hr_plan(text);
