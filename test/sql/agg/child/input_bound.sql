-- A correlated child reads a column of another joined table that has several rows for each scanned row, or the scanned table's own column: the fan-out of
-- the first runs in the scan while the joined table fits the share of the hash memory the scan reads it into (past it the passes over its chunks cost more
-- than the normal plan, explain_why: cost), the one of the second is the join of its arms' numbers, which Sift Aggregate runs.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE facts (id int, dim_a_id int, amount float8);
INSERT INTO facts SELECT i, i, i FROM generate_series(1, 100) i;
CREATE INDEX facts_col ON facts USING sift_col (id, dim_a_id, amount);
CREATE TABLE items (dim_a_id int, v int);
INSERT INTO items SELECT 1 + i % 100, i FROM generate_series(1, 20000) i;
CREATE INDEX ON items (dim_a_id);
VACUUM (FREEZE, ANALYZE) facts, items;
CREATE FUNCTION plan_has_scan(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text; found bool := false;
BEGIN
  PERFORM set_config(s, 'false', true) FROM unnest(ARRAY['enable_seqscan', 'enable_indexscan', 'enable_bitmapscan', 'enable_indexonlyscan']) s;
  FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP found := found OR l ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)'; END LOOP;
  RETURN found;
END $$;
-- 20,000 distinct values of items.v reach the child through 100 scanned rows: the 20,000 rows of items fit the share of the hash memory, not that of 1 MB of work_mem
SELECT plan_has_scan($q$
 SELECT c.w % 7 AS k, count(*) AS n FROM facts f JOIN items e ON e.dim_a_id = f.dim_a_id
 JOIN LATERAL (SELECT e.v AS w UNION ALL SELECT e.v % 1000) c ON true GROUP BY 1
$q$) AS fanned_out;
-- and counts the rows of the normal plan
CREATE TEMP TABLE scan_rows AS SELECT c.w % 7 AS k, count(*) AS n FROM facts f JOIN items e ON e.dim_a_id = f.dim_a_id
 JOIN LATERAL (SELECT e.v AS w UNION ALL SELECT e.v % 1000) c ON true GROUP BY 1;
SET sift.enable_agg = off;
CREATE TEMP TABLE normal_rows AS SELECT c.w % 7 AS k, count(*) AS n FROM facts f JOIN items e ON e.dim_a_id = f.dim_a_id
 JOIN LATERAL (SELECT e.v AS w UNION ALL SELECT e.v % 1000) c ON true GROUP BY 1;
RESET sift.enable_agg;
SELECT (SELECT count(*) FROM scan_rows) AS result_rows,
       (SELECT count(*) FROM ((TABLE scan_rows EXCEPT ALL TABLE normal_rows) UNION ALL (TABLE normal_rows EXCEPT ALL TABLE scan_rows)) d) AS vs_normal_plan;
DROP TABLE scan_rows, normal_rows;
SET work_mem = '1MB';
SELECT arm, used, slug FROM sift.explain_why($q$
 SELECT c.w % 7 AS k, count(*) AS n FROM facts f JOIN items e ON e.dim_a_id = f.dim_a_id
 JOIN LATERAL (SELECT e.v AS w UNION ALL SELECT e.v % 1000) c ON true GROUP BY 1
$q$);
RESET work_mem;
-- the scanned table's own column: 100 inputs
SELECT plan_has_scan($q$
 SELECT c.w % 7 AS k, count(*) AS n FROM facts f JOIN items e ON e.dim_a_id = f.dim_a_id
 JOIN LATERAL (SELECT f.id AS w UNION ALL SELECT f.id % 1000) c ON true GROUP BY 1
$q$) AS scanned_column;
-- arms that may raise (e.v * 2 overflows) over a joined table: PostgreSQL may run them for rows of either table the join drops, as its join order puts the
-- child below the join or above it; the normal plan
SELECT plan_has_scan($q$
 SELECT c.w % 7 AS k, count(*) AS n FROM facts f JOIN items e ON e.dim_a_id = f.dim_a_id
 JOIN LATERAL (SELECT e.v * 2 AS w UNION ALL SELECT -e.v) c ON true GROUP BY 1
$q$) AS raising_arms;
DROP FUNCTION plan_has_scan(text);
DROP TABLE facts, items;
