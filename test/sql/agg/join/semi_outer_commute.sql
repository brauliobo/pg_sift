-- Wave H2: residual ON inequalities on non-unique SEMI/ANTI joins and left-deep commuting outer joins
-- (spine LEFT JOIN facts LEFT JOIN dims when dims ON is strict on facts).
-- Parity + EXPLAIN (COSTS OFF) across sift_col and sift_table (works on both Format 2 and Format 1).
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

\ir test/common/sql/agg/base.sql
\set ECHO none
CREATE FUNCTION plan_has_lookup(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Lookup Joins:' THEN RETURN true; END IF;
	END LOOP;
	RETURN false;
END $$;
\set ECHO all

CREATE TABLE h2_f (
	id int, k int, b int, dim_id int, threshold int, nz int, val int, kind text
) WITH (autovacuum_enabled = false);
INSERT INTO h2_f
SELECT i, 1 + (i % 10), i % 4,
       CASE WHEN i % 7 = 0 THEN 999 WHEN i % 11 = 0 THEN NULL ELSE 10 + (i % 2) * 10 END,
       i % 5,
       CASE WHEN i = 15 THEN 0 ELSE 1 + (i % 5) END,
       i,
       CASE WHEN i % 2 = 0 THEN 'a' ELSE 'b' END
FROM generate_series(1, 2000) i;
-- NULL keys, unmatched keys, zero divisor on unmatched key (k=99), and multi-row residual matches
INSERT INTO h2_f VALUES
	(2001, NULL, 1, 10, 1, 1, 100, 'c'),
	(2002, 1, NULL, NULL, 1, 0, 100, 'c'),
	(2003, 99, 1, 10, 0, 0, 100, 'c'),
	(2004, 5, 1, 10, 100, 1, 100, 'c'),
	(2005, 50, 1, 10, 0, 0, 100, 'c');
CREATE INDEX h2_f_col ON h2_f USING sift_col (id, k, b, dim_id, threshold, nz, val, kind);

CREATE TABLE h2_ft (LIKE h2_f) USING sift_table;
INSERT INTO h2_ft SELECT * FROM h2_f;

CREATE TABLE h2_f_empty (LIKE h2_f) WITH (autovacuum_enabled = false);
CREATE INDEX h2_f_empty_col ON h2_f_empty USING sift_col (id, k, b, dim_id, threshold, nz, val, kind);

-- non-unique keys with mixed passing, failing, NULL scores, duplicate rows, and NULL keys
CREATE TABLE h2_d (id int, k int, b int, score int, val int, label text, kind text);
INSERT INTO h2_d VALUES
	(10, 1, 1, 1, 10, 'd10_low', 'a'),
	(10, 1, 1, 4, 20, 'd10_hi', 'b'),
	(10, 1, 1, 4, 20, 'd10_hi_dup', 'b'),
	(10, 1, 1, NULL, 5, 'd10_null', 'a'),
	(20, 2, 2, 2, 30, 'd20_a', 'a'),
	(20, 2, 2, 3, 40, 'd20_b', 'b'),
	(30, 3, 3, NULL, 50, 'd30_null', 'a'),
	(40, 4, 0, 0, 60, 'd40_zero', 'b'),
	(50, 5, 1, 10, 70, 'd50_ok', 'a'),
	(50, 5, 1, 0, 80, 'd50_zero', 'a'),
	(60, NULL, 1, 99, 90, 'd60_nullk', 'a');

CREATE TABLE h2_d_empty (LIKE h2_d);
CREATE TABLE h2_d2 (id int, tag text);
INSERT INTO h2_d2 VALUES (0, 'b0'), (1, 'b1'), (2, 'b2');

-- spine with duplicate keys, unmatched key (99), and NULL key
CREATE TABLE h2_spine (k int, lim int, fallback_id int, kind text, label text);
INSERT INTO h2_spine VALUES
	(1, 100, 10, 'a', 's1'),
	(1, 500, 10, 'a', 's1_dup'),
	(2, 100, 20, 'b', 's2'),
	(99, 100, 10, 'a', 's99_unmatched'),
	(NULL, 100, 10, 'a', 's_null');
CREATE TABLE h2_spine_empty (LIKE h2_spine);

VACUUM (FREEZE, ANALYZE) h2_f, h2_ft, h2_f_empty;
ANALYZE h2_d, h2_d_empty, h2_d2, h2_spine, h2_spine_empty;

-- ===== Part 1: Non-unique SEMI / ANTI with residual ON inequalities =====
EXPLAIN (COSTS OFF)
SELECT f.kind, count(*) FROM h2_f f
WHERE EXISTS (SELECT 1 FROM h2_d d WHERE d.k = f.k AND d.score > f.threshold)
GROUP BY 1 ORDER BY 1;

EXPLAIN (COSTS OFF)
SELECT f.kind, count(*) FROM h2_f f
WHERE NOT EXISTS (SELECT 1 FROM h2_d d WHERE d.k = f.k AND d.score > f.threshold)
GROUP BY 1 ORDER BY 1;

EXPLAIN (COSTS OFF)
SELECT f.kind, count(*) FROM h2_ft f
WHERE EXISTS (SELECT 1 FROM h2_d d WHERE d.k = f.k AND d.score > f.threshold)
GROUP BY 1 ORDER BY 1;

CREATE TABLE h2_semi_cases (n int, expect_lookup bool, q text);
INSERT INTO h2_semi_cases VALUES
	(1, true,  $$SELECT f.kind, count(*), sum(f.val) FROM h2_f f WHERE EXISTS (SELECT 1 FROM h2_d d WHERE d.k = f.k AND d.score > f.threshold) GROUP BY 1$$),
	(2, true,  $$SELECT f.kind, count(*), sum(f.val) FROM h2_f f WHERE NOT EXISTS (SELECT 1 FROM h2_d d WHERE d.k = f.k AND d.score > f.threshold) GROUP BY 1$$),
	(3, true,  $$SELECT f.kind, count(*) FROM h2_ft f WHERE EXISTS (SELECT 1 FROM h2_d d WHERE d.k = f.k AND d.score > f.threshold) GROUP BY 1$$),
	(4, true,  $$SELECT f.kind, count(*) FROM h2_ft f WHERE NOT EXISTS (SELECT 1 FROM h2_d d WHERE d.k = f.k AND d.score > f.threshold) GROUP BY 1$$),
	-- NULL residual semantics and IS DISTINCT FROM
	(5, true,  $$SELECT f.k, count(*) FROM h2_f f WHERE NOT EXISTS (SELECT 1 FROM h2_d d WHERE d.k = f.k AND d.score IS NOT NULL AND d.score > f.threshold) GROUP BY 1$$),
	(6, true,  $$SELECT f.k, count(*) FROM h2_f f WHERE EXISTS (SELECT 1 FROM h2_d d WHERE d.k = f.k AND d.score IS DISTINCT FROM f.threshold) GROUP BY 1$$),
	-- empty dim table
	(7, true,  $$SELECT f.kind, count(*) FROM h2_f f WHERE EXISTS (SELECT 1 FROM h2_d_empty d WHERE d.k = f.k AND d.score > f.threshold) GROUP BY 1$$),
	(8, true,  $$SELECT f.kind, count(*) FROM h2_f f WHERE NOT EXISTS (SELECT 1 FROM h2_d_empty d WHERE d.k = f.k AND d.score > f.threshold) GROUP BY 1$$),
	-- multi-key SEMI & ANTI + residual
	(9, true,  $$SELECT f.kind, count(*) FROM h2_f f WHERE EXISTS (SELECT 1 FROM h2_d d WHERE d.k = f.k AND d.b = f.b AND d.score > f.threshold) GROUP BY 1$$),
	(10, true, $$SELECT f.kind, count(*) FROM h2_f f WHERE NOT EXISTS (SELECT 1 FROM h2_d d WHERE d.k = f.k AND d.b = f.b AND d.score > f.threshold) GROUP BY 1$$),
	-- NULL join keys
	(11, true, $$SELECT count(*) FROM h2_f f WHERE f.k IS NULL AND EXISTS (SELECT 1 FROM h2_d d WHERE d.k = f.k AND d.score > f.threshold)$$ ),
	(12, true, $$SELECT count(*) FROM h2_f f WHERE f.k IS NULL AND NOT EXISTS (SELECT 1 FROM h2_d d WHERE d.k = f.k AND d.score > f.threshold)$$ ),
	-- raising quals: const-EC 0-key SEMI with fact-pushed raising filter (k=99, threshold=0: Sift serves and raises like PG),
	-- plus dim-side raising residuals (k=5, k=4: must fall back to preserve error order)
	(13, true,  $$SELECT count(*) FROM h2_f f WHERE f.k = 99 AND EXISTS (SELECT 1 FROM h2_d d WHERE d.k = f.k AND 10 / f.threshold > 0)$$ ),
	(14, false, $$SELECT count(*) FROM h2_f f WHERE f.k = 5 AND EXISTS (SELECT 1 FROM h2_d d WHERE d.k = f.k AND 10 / d.score > 0)$$ ),
	(15, false, $$SELECT count(*) FROM h2_f f WHERE f.k = 4 AND EXISTS (SELECT 1 FROM h2_d d WHERE d.k = f.k AND 10 / d.score > 0)$$ ),
	(16, false, $$SELECT count(*) FROM h2_f f WHERE f.k = 5 AND NOT EXISTS (SELECT 1 FROM h2_d d WHERE d.k = f.k AND 10 / d.score > 0)$$ ),
	-- volatile residual expression (must fall back cleanly and match PG)
	(17, false, $$SELECT f.kind, count(*) FROM h2_f f WHERE EXISTS (SELECT 1 FROM h2_d d WHERE d.k = f.k AND d.score > f.threshold AND random() >= 0) GROUP BY 1$$ ),
	(18, false, $$SELECT f.kind, count(*) FROM h2_f f WHERE NOT EXISTS (SELECT 1 FROM h2_d d WHERE d.k = f.k AND d.score > f.threshold AND random() < -1) GROUP BY 1$$ );

SELECT n,
       plan_has_lookup(q) = expect_lookup AS plan_ok,
       runq(q, true) = runq(q, false) AS same
FROM h2_semi_cases ORDER BY n;

-- multi-batch cursor (>2048 pairs per batch) + small work_mem partitioning (nparts > 1)
CREATE TABLE h2_big_d (k int, score int);
INSERT INTO h2_big_d SELECT 1 + (i % 10), i % 8 FROM generate_series(1, 500) i;
ANALYZE h2_big_d;
BEGIN;
SET LOCAL work_mem = '64kB';
SELECT runq($$SELECT f.kind, count(*) FROM h2_f f WHERE EXISTS (SELECT 1 FROM h2_big_d d WHERE d.k = f.k AND d.score > f.threshold) GROUP BY 1$$, true) =
       runq($$SELECT f.kind, count(*) FROM h2_f f WHERE EXISTS (SELECT 1 FROM h2_big_d d WHERE d.k = f.k AND d.score > f.threshold) GROUP BY 1$$, false) AS multi_batch_semi_same,
       runq($$SELECT f.kind, count(*) FROM h2_f f WHERE NOT EXISTS (SELECT 1 FROM h2_big_d d WHERE d.k = f.k AND d.score > f.threshold) GROUP BY 1$$, true) =
       runq($$SELECT f.kind, count(*) FROM h2_f f WHERE NOT EXISTS (SELECT 1 FROM h2_big_d d WHERE d.k = f.k AND d.score > f.threshold) GROUP BY 1$$, false) AS multi_batch_anti_same;
COMMIT;

-- ===== Part 2: Left-deep commuting outer joins (spine LEFT JOIN facts LEFT JOIN dims) =====
EXPLAIN (COSTS OFF)
SELECT s.label, count(*), count(f.id), count(d.id), sum(d.val), coalesce(max(d.label), 'none')
FROM h2_spine s
LEFT JOIN h2_f f ON s.k = f.k
LEFT JOIN h2_d d ON d.id = f.dim_id
GROUP BY 1 ORDER BY 1;

EXPLAIN (COSTS OFF)
SELECT s.label, count(*), count(f.id), count(d.id), sum(d.val)
FROM h2_spine s
LEFT JOIN h2_ft f ON s.k = f.k
LEFT JOIN h2_d d ON d.id = f.dim_id
GROUP BY 1 ORDER BY 1;

CREATE EXTENSION pg_sift_helpers;
ALTER FUNCTION runq(text, bool) SET sift.enable_agg = on;
CREATE TEMP VIEW h2_refusals AS
WITH plans AS MATERIALIZED (
	SELECT case_name, q, sift_helpers.plan_text(q) AS plan,
	       (SELECT slug FROM sift.explain_why(q) WHERE arm = 'single' AND NOT used AND scan_cost IS NULL) AS refusal_slug
	FROM (VALUES
		('non_strict', $q$SELECT s.label, count(*) FROM h2_spine s LEFT JOIN h2_f f ON s.k = f.k
			LEFT JOIN h2_d d ON d.id = f.dim_id OR d.id = s.fallback_id GROUP BY 1 ORDER BY 1$q$),
		('cross_spine', $q$SELECT s.label, count(*) FROM h2_spine s LEFT JOIN h2_f f ON s.k = f.k
			LEFT JOIN h2_d d ON d.id = f.dim_id AND d.kind = s.kind GROUP BY 1 ORDER BY 1$q$)
	) cases(case_name, q)
), results AS MATERIALIZED (
	SELECT case_name, plan, refusal_slug, runq(q, true)::jsonb AS sift_rows, runq(q, false)::jsonb AS pg_rows
	FROM plans
)
SELECT case_name, plan !~ 'Custom Scan \(Sift' AS refused, refusal_slug,
       regexp_count(plan, '(Left|Right) Join') = 2 AND plan LIKE '%Group Key: s.label%' AS pg_join_shape,
       jsonb_array_length(sift_rows) > 0 AND sift_rows = pg_rows AS same
FROM results;

\pset format unaligned
SELECT * FROM h2_refusals ORDER BY case_name;
BEGIN;
SET LOCAL seq_page_cost TO DEFAULT;
SET LOCAL random_page_cost TO DEFAULT;
SELECT * FROM h2_refusals ORDER BY case_name;
COMMIT;
\pset format aligned
DROP VIEW h2_refusals;
DROP EXTENSION pg_sift_helpers;

CREATE TABLE h2_outer_cases (n int, expect_lookup bool, q text);
INSERT INTO h2_outer_cases VALUES
	(1, true,  $$SELECT s.label, count(*), count(f.id), count(d.id), sum(d.val), coalesce(max(d.label), 'none') FROM h2_spine s LEFT JOIN h2_f f ON s.k = f.k LEFT JOIN h2_d d ON d.id = f.dim_id GROUP BY 1$$),
	(2, true,  $$SELECT s.label, coalesce(d.label, 'none'), count(*), count(f.id), count(d.id), sum(d.val) FROM h2_spine s LEFT JOIN h2_f f ON s.k = f.k LEFT JOIN h2_d d ON d.id = f.dim_id GROUP BY 1, 2$$),
	(3, true,  $$SELECT s.label, count(*), count(f.id), count(d.id), sum(d.val), coalesce(max(d.label), 'none') FROM h2_spine s LEFT JOIN h2_ft f ON s.k = f.k LEFT JOIN h2_d d ON d.id = f.dim_id GROUP BY 1$$),
	-- non-strict & cross-spine ON refused
	(4, false, $$SELECT s.label, count(*), count(d.id) FROM h2_spine s LEFT JOIN h2_f f ON s.k = f.k LEFT JOIN h2_d d ON d.id = f.dim_id OR d.id = s.fallback_id GROUP BY 1$$),
	(5, false, $$SELECT s.label, count(*), count(d.id) FROM h2_spine s LEFT JOIN h2_f f ON s.k = f.k LEFT JOIN h2_d d ON d.id = coalesce(f.dim_id, 0) GROUP BY 1$$),
	(6, false, $$SELECT s.label, count(*), count(d.id) FROM h2_spine s LEFT JOIN h2_f f ON s.k = f.k LEFT JOIN h2_d d ON d.id = f.dim_id AND d.kind = s.kind GROUP BY 1$$),
	-- outer WHERE filters
	(7, true,  $$SELECT s.label, count(*), count(f.id), count(d.id) FROM h2_spine s LEFT JOIN h2_f f ON s.k = f.k LEFT JOIN h2_d d ON d.id = f.dim_id WHERE d.kind IS NULL GROUP BY 1$$),
	(8, true,  $$SELECT s.label, count(*), count(f.id), count(d.id) FROM h2_spine s LEFT JOIN h2_f f ON s.k = f.k LEFT JOIN h2_d d ON d.id = f.dim_id WHERE coalesce(d.kind, 'none') = 'none' GROUP BY 1$$),
	(9, true,  $$SELECT s.label, count(*) FROM h2_spine s LEFT JOIN h2_f f ON s.k = f.k LEFT JOIN h2_d d ON d.id = f.dim_id WHERE f.id IS NULL GROUP BY 1$$),
	(10, true, $$SELECT s.label, count(*), sum(d.val) FROM h2_spine s LEFT JOIN h2_f f ON s.k = f.k LEFT JOIN h2_d d ON d.id = f.dim_id WHERE d.kind = 'a' GROUP BY 1$$),
	(11, true, $$SELECT s.label, count(*), count(d.id) FROM h2_spine s LEFT JOIN h2_f f ON s.k = f.k LEFT JOIN h2_d d ON d.id = f.dim_id WHERE s.kind = 'a' GROUP BY 1$$),
	-- ON inequalities on spine and dims + two commuting LEFT JOINs
	(12, true, $$SELECT s.label, count(*), count(f.id), count(d.id) FROM h2_spine s LEFT JOIN h2_f f ON s.k = f.k AND s.lim < f.val LEFT JOIN h2_d d ON d.id = f.dim_id AND d.score > f.threshold GROUP BY 1$$),
	(13, true, $$SELECT s.label, count(*), count(d.id), count(d2.id) FROM h2_spine s LEFT JOIN h2_f f ON s.k = f.k LEFT JOIN h2_d d ON d.id = f.dim_id LEFT JOIN h2_d2 d2 ON d2.id = f.b GROUP BY 1$$),
	-- empty tables
	(14, true, $$SELECT s.label, count(*), count(f.id), count(d.id) FROM h2_spine s LEFT JOIN h2_f_empty f ON s.k = f.k LEFT JOIN h2_d d ON d.id = f.dim_id GROUP BY 1$$),
	(15, true, $$SELECT s.label, count(*), count(f.id), count(d.id) FROM h2_spine s LEFT JOIN h2_f f ON s.k = f.k LEFT JOIN h2_d_empty d ON d.id = f.dim_id GROUP BY 1$$),
	(16, true, $$SELECT s.label, count(*) FROM h2_spine_empty s LEFT JOIN h2_f f ON s.k = f.k LEFT JOIN h2_d d ON d.id = f.dim_id GROUP BY 1$$),
	-- PlaceHolderVars & raising expressions
	(17, true, $$SELECT s.label, count(*), sum(f.tag), coalesce(max(f.tag), 0) FROM h2_spine s LEFT JOIN (SELECT k, dim_id, 1 AS tag FROM h2_f) f ON s.k = f.k LEFT JOIN h2_d d ON d.id = f.dim_id GROUP BY 1$$),
	(18, false, $$SELECT s.label, count(*), sum(d.tag) FROM h2_spine s LEFT JOIN h2_f f ON s.k = f.k LEFT JOIN (SELECT id, 1 AS tag FROM h2_d) d ON d.id = f.dim_id GROUP BY 1$$),
	(19, false, $$SELECT s.label, count(d.id) FROM h2_spine s LEFT JOIN h2_f f ON s.k = f.k LEFT JOIN h2_d d ON d.id = f.dim_id AND 10 / f.nz > 0 GROUP BY 1$$),
	(20, true, $$SELECT s.label, sum(10 / f.nz) FROM h2_spine s LEFT JOIN h2_f f ON s.k = f.k LEFT JOIN h2_d d ON d.id = f.dim_id WHERE s.k = 99 GROUP BY 1$$);

SELECT n,
       plan_has_lookup(q) = expect_lookup AS plan_ok,
       runq(q, true) = runq(q, false) AS same
FROM h2_outer_cases ORDER BY n;

-- ===== Part 3: Preserved LEFT/FULL join over a nested LEFT join whose LHS is the fact table =====
CREATE TABLE h2_ent (id int PRIMARY KEY, tenant_id int, grp int, prop int);
INSERT INTO h2_ent SELECT i, 1 + i % 5, i % 12, CASE WHEN i % 3 = 0 THEN NULL ELSE i % 40 END FROM generate_series(1, 60) i;
CREATE INDEX h2_ent_col ON h2_ent USING sift_col (id, tenant_id, grp, prop);
CREATE TABLE h2_grp (grp int, prop int);
INSERT INTO h2_grp SELECT i % 12, CASE WHEN i % 7 = 0 THEN NULL ELSE (i * 7) % 40 END FROM generate_series(1, 30) i;
VACUUM (FREEZE, ANALYZE) h2_ent;
ANALYZE h2_grp;

CREATE TABLE h2_pres_cases (n int, q text);
INSERT INTO h2_pres_cases VALUES
	(1, $$SELECT f.kind, count(*), sum(f.val) FROM h2_f f LEFT JOIN (h2_ent a LEFT JOIN h2_grp g ON g.grp = a.grp) ON (f.dim_id = coalesce(a.prop, g.prop) OR f.k = a.grp) WHERE f.id <= 100 GROUP BY f.kind ORDER BY 1$$),
	(2, $$SELECT count(*) FROM h2_f f FULL JOIN (h2_ent a LEFT JOIN h2_grp g ON g.grp = a.grp) ON (f.dim_id = coalesce(a.prop, g.prop) OR f.k = a.grp) WHERE f.dim_id IS NOT NULL$$),
	(3, $$SELECT f.kind, count(*) FROM (SELECT * FROM h2_f UNION ALL SELECT * FROM h2_f) f LEFT JOIN (h2_ent a LEFT JOIN h2_grp g ON g.grp = a.grp) ON f.dim_id = 10 AND coalesce(a.prop, g.prop) IS NOT NULL WHERE f.k = 5 GROUP BY f.kind ORDER BY 1$$);

SET sift.agg_force = on;
SELECT n,
       plan_has_lookup(q) AS has_lookup,
       runq(q, true) = runq(q, false) AS same
FROM h2_pres_cases ORDER BY n;
RESET sift.agg_force;

DROP TABLE h2_semi_cases, h2_outer_cases, h2_pres_cases, h2_ent, h2_grp, h2_f, h2_ft, h2_f_empty, h2_d, h2_d_empty, h2_d2, h2_spine, h2_spine_empty, h2_big_d;
DROP FUNCTION plan_has_lookup(text), outcome(text, bool), runs_in_scan(text), runq(text, bool), pushed(text);
