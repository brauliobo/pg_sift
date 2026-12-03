-- The join test a Sift BM25 Search takes from a small table it is joined to (Included-Column and Join Tests) is loaded once and kept for every rescan of the scan: a correlated
-- subquery runs the scan again for each outer row, and a rescan resets the context of the scan, so the tests live in the context of the query.
SET client_min_messages = warning;
CREATE TABLE rs (id int PRIMARY KEY, body text, cat int) WITH (autovacuum_enabled = off);
INSERT INTO rs SELECT g, 'common w' || g % 30, g % 1000 FROM generate_series(1, 20000) g;
CREATE INDEX rs_idx ON rs USING sift (body) INCLUDE (cat);
CREATE TABLE rs_dim (id int PRIMARY KEY, tag text) WITH (autovacuum_enabled = off);
INSERT INTO rs_dim SELECT g, CASE WHEN g % 10 = 0 THEN 'x' ELSE 'y' END FROM generate_series(0, 999) g;
VACUUM ANALYZE rs, rs_dim;
SET max_parallel_workers_per_gather = 0;
-- PostgreSQL 19 names a sub-plan after its kind (SubPlan expr_1): the plans read its number alone
CREATE FUNCTION rs_plan(q text) RETURNS TABLE ("QUERY PLAN" text) LANGUAGE plpgsql AS $$
BEGIN
	RETURN QUERY EXECUTE 'EXPLAIN (COSTS OFF) ' || q;
END $$;
SELECT regexp_replace("QUERY PLAN", 'SubPlan (expr_)?(\d+)', 'SubPlan \2') AS "QUERY PLAN" FROM rs_plan($q$
SELECT t, (SELECT d.id FROM rs d JOIN rs_dim n ON n.id = d.cat WHERE d.body @@> 'common' AND n.tag = 'x' ORDER BY sift.score(d.ctid) DESC, d.id LIMIT 1 OFFSET t)
FROM generate_series(1, 4) t$q$);
SELECT t, (SELECT d.id FROM rs d JOIN rs_dim n ON n.id = d.cat WHERE d.body @@> 'common' AND n.tag = 'x' ORDER BY sift.score(d.ctid) DESC, d.id LIMIT 1 OFFSET t)
FROM generate_series(1, 4) t;
-- a cursor that goes back runs the scan again from the start
BEGIN;
DECLARE rc SCROLL CURSOR FOR SELECT d.id FROM rs d JOIN rs_dim n ON n.id = d.cat WHERE d.body @@> 'common' AND n.tag = 'x' ORDER BY sift.score(d.ctid) DESC, d.id LIMIT 3;
FETCH ALL FROM rc;
MOVE ABSOLUTE 0 IN rc;
FETCH ALL FROM rc;
COMMIT;
DROP TABLE rs, rs_dim;
DROP FUNCTION rs_plan(text);
