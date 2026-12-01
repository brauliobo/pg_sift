-- Frozen row spill with >= 256 grouping sets (257 sets) must preserve set index 256+ without truncating to set 0.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET hash_mem_multiplier = 1;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;

CREATE TABLE facts (
	id int,
	c1 int, c2 int, c3 int, c4 int,
	c5 int, c6 int, c7 int, c8 int,
	value_num float8
) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, 0, 0, 0, 0, 0, 0, 0, 0, 1.0 FROM generate_series(1, 10) i;
CREATE INDEX facts_col ON facts USING sift_col (id, c1, c2, c3, c4, c5, c6, c7, c8, value_num);
VACUUM ANALYZE facts;
INSERT INTO facts
SELECT i, i % 3, i % 2, i % 2, i % 2, i % 2, i % 2, i % 2, i % 2, (i % 17) + 0.5
FROM generate_series(11, 5000) i;

SET sift.agg_force = on;
SET work_mem = '4MB';

CREATE FUNCTION sets_pushed(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)' THEN
			RETURN true;
		END IF;
	END LOOP;
	RETURN false;
END $$;

SELECT sets_pushed('SELECT c1, c2, c3, c4, c5, c6, c7, c8, GROUPING(c1, c2, c3, c4, c5, c6, c7, c8) AS grp, sum(value_num) AS total FROM facts GROUP BY GROUPING SETS (CUBE(c1, c2, c3, c4, c5, c6, c7, c8), (c1))') AS pushed;

SET sift.enable_agg = off;
CREATE TEMP TABLE want AS SELECT c1, c2, c3, c4, c5, c6, c7, c8, GROUPING(c1, c2, c3, c4, c5, c6, c7, c8) AS grp, sum(value_num) AS total FROM facts GROUP BY GROUPING SETS (CUBE(c1, c2, c3, c4, c5, c6, c7, c8), (c1));
SET sift.enable_agg = on;
CREATE TEMP TABLE got AS SELECT c1, c2, c3, c4, c5, c6, c7, c8, GROUPING(c1, c2, c3, c4, c5, c6, c7, c8) AS grp, sum(value_num) AS total FROM facts GROUP BY GROUPING SETS (CUBE(c1, c2, c3, c4, c5, c6, c7, c8), (c1));

SELECT (SELECT count(*) FROM want) AS rows,
       (SELECT count(*) FROM ((TABLE got EXCEPT ALL TABLE want) UNION ALL (TABLE want EXCEPT ALL TABLE got)) d) AS differ;

DROP TABLE got, want;
DROP FUNCTION sets_pushed(text);
DROP TABLE facts;
DROP EXTENSION pg_sift;
