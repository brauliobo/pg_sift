-- Frozen row spill with >= 256 grouping sets (257 sets) must preserve set index 256+ without truncating to set 0.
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

-- Non-folded 257+ grouping sets (g->fold < 0) across F2 sift_col, F1 sift_col, and sift_table under default work_mem = 4MB.
RESET hash_mem_multiplier;
SET work_mem = '4MB';

CREATE TEMP TABLE nf_src AS
SELECT i AS id,
       i % 50 AS c0,
       i % 2 AS c1, (i / 2) % 2 AS c2, (i / 4) % 2 AS c3, (i / 8) % 2 AS c4,
       (i / 16) % 2 AS c5, (i / 32) % 2 AS c6, (i / 64) % 2 AS c7, (i / 128) % 2 AS c8,
       i % 7 AS c9,
       ((i % 17) + 0.5)::float8 AS value_num
FROM generate_series(1, 5000) i;

SET sift.test_create_format1 = off;
CREATE TABLE facts_nf_f2c (LIKE nf_src) WITH (autovacuum_enabled = false);
CREATE TABLE facts_nf_tbl (LIKE nf_src) USING sift_table WITH (autovacuum_enabled = false);
SET sift.test_create_format1 = on;
CREATE TABLE facts_nf_f1c (LIKE nf_src) WITH (autovacuum_enabled = false);
RESET sift.test_create_format1;

INSERT INTO facts_nf_f2c SELECT * FROM nf_src WHERE id <= 10;
INSERT INTO facts_nf_f1c SELECT * FROM nf_src WHERE id <= 10;
INSERT INTO facts_nf_tbl SELECT * FROM nf_src WHERE id <= 10;
CREATE INDEX facts_nf_f2c_col ON facts_nf_f2c USING sift_col (id, c0, c1, c2, c3, c4, c5, c6, c7, c8, c9, value_num);
SET sift.test_create_format1 = on;
CREATE INDEX facts_nf_f1c_col ON facts_nf_f1c USING sift_col (id, c0, c1, c2, c3, c4, c5, c6, c7, c8, c9, value_num);
RESET sift.test_create_format1;
VACUUM ANALYZE facts_nf_f2c, facts_nf_f1c, facts_nf_tbl;

INSERT INTO facts_nf_f2c SELECT * FROM nf_src WHERE id > 10;
INSERT INTO facts_nf_f1c SELECT * FROM nf_src WHERE id > 10;
INSERT INTO facts_nf_tbl SELECT * FROM nf_src WHERE id > 10;
DROP TABLE nf_src;

CREATE FUNCTION check_nf_257(tbl text) RETURNS TABLE (flavor text, pushed bool, rows bigint, differ bigint) LANGUAGE plpgsql AS $$
DECLARE
	q text := format(
		'SELECT c0, c1, c2, c3, c4, c5, c6, c7, c8, c9, GROUPING(c0, c1, c2, c3, c4, c5, c6, c7, c8, c9) AS grp, sum(value_num) AS total FROM %I GROUP BY c0, GROUPING SETS (CUBE(c1, c2, c3, c4, c5, c6, c7, c8), (c9))',
		tbl);
BEGIN
	IF tbl = 'facts_nf_tbl' THEN
		SET LOCAL enable_seqscan = on;
	ELSE
		SET LOCAL enable_seqscan = off;
	END IF;
	SET LOCAL sift.enable_agg = on;
	pushed := sets_pushed(q);
	DROP TABLE IF EXISTS nf_want;
	DROP TABLE IF EXISTS nf_got;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE nf_want AS ' || q;
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'CREATE TEMP TABLE nf_got AS ' || q;
	flavor := tbl;
	SELECT count(*) INTO rows FROM nf_want;
	SELECT count(*) INTO differ FROM ((TABLE nf_got EXCEPT ALL TABLE nf_want) UNION ALL (TABLE nf_want EXCEPT ALL TABLE nf_got)) d;
	DROP TABLE nf_got, nf_want;
	RETURN NEXT;
END $$;

SELECT * FROM check_nf_257('facts_nf_f2c')
UNION ALL
SELECT * FROM check_nf_257('facts_nf_f1c')
UNION ALL
SELECT * FROM check_nf_257('facts_nf_tbl');

DROP FUNCTION check_nf_257(text);
DROP TABLE facts_nf_f2c, facts_nf_f1c, facts_nf_tbl;
DROP FUNCTION sets_pushed(text);
DROP TABLE facts;
