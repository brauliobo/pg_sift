-- Ranked LATERAL sub-selects (ORDER BY .. LIMIT n [OFFSET m]) with non-selected and mixed ORDER BY columns:
-- sift_key1..k must not collide with ORDER BY resjunk ressortgrouprefs in ranked_query(), and non-selected
-- ORDER BY expressions referencing outer columns must be rejected by levels_walker.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;

\ir test/common/sql/agg/base.sql
\set ECHO none

CREATE TABLE facts (id int, grp int, k2 int, x int) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT g, g % 5, g % 3, g % 10 FROM generate_series(1, 3000) g;
CREATE INDEX facts_col ON facts USING sift_col (id, grp, k2, x);

CREATE TABLE facts_tbl (LIKE facts) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO facts_tbl SELECT * FROM facts;

CREATE TABLE lookup_tbl (id int, k1 text, k2 int, priority int, mapped text);
INSERT INTO lookup_tbl VALUES
	(1,  'k0', 0, 10, 'low0'),   (2,  'k0', 0, 90, 'hi0'),    (3,  'k0', 0, 50, 'mid0'),   (4,  'k0', 0, 80, 'hi0b'),
	(5,  'k0', 1, 25, 'k0_1_a'), (6,  'k0', 1, 75, 'k0_1_b'), (7,  'k0', 1, 55, 'k0_1_c'), (8,  'k0', 1, 95, 'k0_1_d'),
	(9,  'k1', 0, 30, 'a1'),     (10, 'k1', 0, 70, 'b1'),     (11, 'k1', 0, 20, 'c1'),     (12, 'k1', 0, 60, 'd1'),
	(13, 'k1', 2, 15, 'e1'),     (14, 'k1', 2, 85, 'f1'),     (15, 'k1', 2, 45, 'g1'),     (16, 'k1', 2, 65, 'h1'),
	(17, 'k2', 1, 40, 'a2'),     (18, 'k2', 1, 10, 'b2'),     (19, 'k2', 1, 95, 'c2'),     (20, 'k2', 1, 85, 'd2'),
	(21, 'k3', 0, 10, NULL),     (22, 'k3', 0, 50, 'm3');

VACUUM (FREEZE, ANALYZE) facts, facts_tbl, lookup_tbl;

-- EXPLAIN proving WindowAgg partitions by join keys and orders by non-selected priority DESC, id
CREATE FUNCTION lro_plan(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		CONTINUE WHEN l ~ '^\s*Window: ';
		RETURN NEXT regexp_replace(l, 'OVER w\d+', 'OVER (?)');
	END LOOP;
END $$;

SELECT lro_plan AS "QUERY PLAN" FROM lro_plan($$
SELECT l.mapped, count(*)
FROM facts f
LEFT JOIN LATERAL (
	SELECT mapped FROM lookup_tbl WHERE k1 = 'k' || f.grp ORDER BY priority DESC, id LIMIT 3
) l ON true
GROUP BY 1
$$);

SELECT lro_plan AS "QUERY PLAN" FROM lro_plan($$
SELECT l.mapped, count(*)
FROM facts f
LEFT JOIN LATERAL (
	SELECT mapped FROM lookup_tbl WHERE k1 = 'k' || f.grp AND k2 = f.k2 ORDER BY priority DESC, id LIMIT 2 OFFSET 1
) l ON true
GROUP BY 1
$$);

CREATE TABLE lro_cases (name text, sql text);
INSERT INTO lro_cases VALUES
	('1_single_limit3',
	 $$SELECT l.mapped, count(*) FROM %s f LEFT JOIN LATERAL (SELECT mapped FROM lookup_tbl WHERE k1 = 'k' || f.grp ORDER BY priority DESC, id LIMIT 3) l ON true GROUP BY 1$$),
	('2_single_offset1',
	 $$SELECT l.mapped, count(*) FROM %s f LEFT JOIN LATERAL (SELECT mapped FROM lookup_tbl WHERE k1 = 'k' || f.grp ORDER BY priority DESC, id LIMIT 2 OFFSET 1) l ON true GROUP BY 1$$),
	('3_mixed_junk_first',
	 $$SELECT l.mapped, count(*) FROM %s f LEFT JOIN LATERAL (SELECT mapped, id FROM lookup_tbl WHERE k1 = 'k' || f.grp ORDER BY priority DESC, id LIMIT 3) l ON true GROUP BY 1$$),
	('4_mixed_sel_first',
	 $$SELECT l.mapped, count(*) FROM %s f LEFT JOIN LATERAL (SELECT mapped, id FROM lookup_tbl WHERE k1 = 'k' || f.grp ORDER BY id, priority DESC LIMIT 2 OFFSET 1) l ON true GROUP BY 1$$),
	('5_order_includes_key',
	 $$SELECT l.mapped, count(*) FROM %s f LEFT JOIN LATERAL (SELECT mapped FROM lookup_tbl WHERE k1 = 'k' || f.grp ORDER BY k1 DESC, priority DESC, id LIMIT 3) l ON true GROUP BY 1$$),
	('6_multikey_limit3',
	 $$SELECT l.mapped, count(*) FROM %s f LEFT JOIN LATERAL (SELECT mapped FROM lookup_tbl WHERE k1 = 'k' || f.grp AND k2 = f.k2 ORDER BY priority DESC, id LIMIT 3) l ON true GROUP BY 1$$),
	('7_multikey_offset1',
	 $$SELECT l.mapped, count(*) FROM %s f LEFT JOIN LATERAL (SELECT mapped FROM lookup_tbl WHERE k1 = 'k' || f.grp AND k2 = f.k2 ORDER BY priority DESC, id LIMIT 2 OFFSET 1) l ON true GROUP BY 1$$),
	('8_multikey_mixed',
	 $$SELECT l.mapped, count(*) FROM %s f LEFT JOIN LATERAL (SELECT mapped, priority FROM lookup_tbl WHERE k1 = 'k' || f.grp AND k2 = f.k2 ORDER BY priority DESC, id LIMIT 2 OFFSET 1) l ON true GROUP BY 1$$),
	('9_gated_offset1',
	 $$SELECT l.mapped, count(*) FROM %s f LEFT JOIN LATERAL (SELECT mapped FROM lookup_tbl WHERE k1 = 'k' || f.grp AND f.x > 2 ORDER BY priority DESC, id LIMIT 2 OFFSET 1) l ON true GROUP BY 1$$),
	('a_inner_offset1',
	 $$SELECT l.mapped, count(*) FROM %s f JOIN LATERAL (SELECT mapped FROM lookup_tbl WHERE k1 = 'k' || f.grp AND k2 = f.k2 ORDER BY priority DESC, id LIMIT 2 OFFSET 1) l ON true GROUP BY 1$$),
	('b_outer_order_fallback',
	 $$SELECT l.mapped, count(*) FROM %s f LEFT JOIN LATERAL (SELECT mapped FROM lookup_tbl WHERE k1 = 'k' || f.grp ORDER BY f.x DESC, priority DESC, id LIMIT 3) l ON true GROUP BY 1$$);

CREATE TABLE phv_dims (id int PRIMARY KEY, val int);
INSERT INTO phv_dims SELECT g, CASE WHEN g % 2 = 0 THEN g ELSE NULL END FROM generate_series(1, 22) g;
ANALYZE phv_dims;

INSERT INTO lro_cases VALUES
	('c_const_phv_order',
	 $$SELECT l.mapped, count(*) FROM %s f LEFT JOIN LATERAL (SELECT lt.mapped FROM lookup_tbl lt LEFT JOIN (SELECT id, 42 AS c FROM phv_dims) d ON d.id = lt.id WHERE lt.k1 = 'k' || f.grp ORDER BY d.c DESC NULLS LAST, lt.priority DESC, lt.id LIMIT 3) l ON true GROUP BY 1$$),
	('d_var_phv_where',
	 $$SELECT l.mapped, count(*) FROM %s f LEFT JOIN LATERAL (SELECT lt.mapped FROM lookup_tbl lt LEFT JOIN (SELECT id, coalesce(val, 0) AS c FROM phv_dims) d ON d.id = lt.id WHERE lt.k1 = 'k' || f.grp AND d.c IS NOT NULL ORDER BY lt.priority DESC, lt.id LIMIT 3) l ON true GROUP BY 1$$);

SELECT c.name, r.rel,
	(runq(format(c.sql, r.rel), true) NOT LIKE 'ERR %' AND runq(format(c.sql, r.rel), true) = runq(format(c.sql, r.rel), false)) AS same,
	pushed(format(c.sql, r.rel)) AS pushed
FROM lro_cases c
CROSS JOIN (VALUES ('facts'), ('facts_tbl')) r(rel)
ORDER BY c.name, r.rel;

DROP TABLE lro_cases, facts, facts_tbl, lookup_tbl, phv_dims;
DROP FUNCTION outcome(text, bool), runs_in_scan(text), runq(text, bool), pushed(text), lro_plan(text);
