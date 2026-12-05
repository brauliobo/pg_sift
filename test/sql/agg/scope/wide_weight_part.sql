\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE FUNCTION pg_temp.plan_of(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE result jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, COSTS ON, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO result;
	RETURN result->0->'Plan';
END $$;

CREATE FUNCTION pg_temp.same(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE actual jsonb; expected jsonb;
BEGIN
	EXECUTE 'SELECT jsonb_agg(r) FROM (' || q || ') r' INTO actual;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT jsonb_agg(r) FROM (' || q || ') r' INTO expected;
	SET LOCAL sift.enable_agg = on;
	RETURN actual IS NOT DISTINCT FROM expected;
END $$;

-- =========================================================================
-- Shared fixtures: generic OLAP scope pairs + wide facts
-- =========================================================================
CREATE TABLE scope_pairs (
	entity_id int NOT NULL,
	scope_id int NOT NULL,
	PRIMARY KEY (scope_id, entity_id)
) WITH (autovacuum_enabled = false);
CREATE INDEX scope_pairs_journal ON scope_pairs USING sift_col (entity_id, scope_id)
	WITH (track_changes = 'ctid');

-- Scope 1: entities 1..40 (for C4 wide aggs)
INSERT INTO scope_pairs SELECT e, 1 FROM generate_series(1, 40) e;
-- Scopes 2..101 (100 scopes): entities 1..10 appear in all 100 (weight=100),
-- entities 11..20 appear in scopes 2..51 (weight=50), entities 21..30 only in scope 2 (weight=1)
INSERT INTO scope_pairs SELECT e, s FROM generate_series(1, 10) e, generate_series(2, 101) s;
INSERT INTO scope_pairs SELECT e, s FROM generate_series(11, 20) e, generate_series(2, 51) s;
INSERT INTO scope_pairs SELECT e, 2 FROM generate_series(21, 30) e;
-- Scope 200: entities 1..80 (for T4-15 group estimate > 1000)
INSERT INTO scope_pairs SELECT e, 200 FROM generate_series(1, 80) e;

CREATE TABLE wide_facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_ts timestamp NOT NULL,
	code text,
	m1 int, m2 int, m3 int, m4 int, m5 int, m6 int, m7 int,
	m8 int, m9 int, m10 int, m11 int, m12 int, m13 int, m14 float8,
	n1 numeric(10, 2),
	grp int NOT NULL,
	extra int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO wide_facts
SELECT i,
       1 + (i % 1200),
       TIMESTAMP '2025-01-01' + ((i % 3) * interval '1 month') + (i % 1000) * interval '1 minute',
       CASE WHEN i % 13 = 0 THEN NULL ELSE 'c' || (i % 9) END,
       CASE WHEN i % 11 = 0 THEN NULL ELSE (i % 17) END,
       (i % 19) - 5,
       (i % 23),
       (i % 29),
       (i % 31),
       (i % 37),
       (i % 41),
       (i % 43),
       (i % 47),
       (i % 53),
       (i % 59),
       (i % 61),
       (i % 67),
       CASE WHEN i % 17 = 0 THEN NULL ELSE ((i % 25) * 0.5)::float8 END,
       CASE WHEN i % 29 = 0 THEN 'NaN'::numeric(10,2)
            WHEN i % 19 = 0 THEN NULL
            ELSE ((i % 100) * 0.25)::numeric(10,2) END,
       i % 2500,
       i % 7
FROM generate_series(1, 24000) i;

-- Put m1..m14 first among numeric columns so all 14 are summarized measures (SIFT_SCOPE_LAYOUT_MEAS=16)
CREATE INDEX wide_facts_col ON wide_facts USING sift_col (
	entity_id, event_ts, m1, m2, m3, m4, m5, m6, m7, m8, m9, m10, m11, m12, m13, m14, n1,
	id, grp, extra, code
) WITH (
	key_order = 'entity_id, event_ts',
	scope = 'scope_id: entity_id -> scope_pairs(entity_id, scope_id)',
	track_changes = 'ctid'
);
VACUUM (FREEZE, ANALYZE) scope_pairs, wide_facts;

-- =========================================================================
-- 1. C4: 65+ distinct aggregates + s.scope_id + date_trunc('month', event_ts)
--    First: 64 aggs BEFORE s.scope_id + 6 more aggs (triggers OOB col[64+] pre-fix)
-- =========================================================================
\set q_c4_tail 'SELECT count(*), count(m1), sum(m1), avg(m1), min(m1), max(m1), count(m2), sum(m2), avg(m2), min(m2), max(m2), count(m3), sum(m3), avg(m3), min(m3), max(m3), count(m4), sum(m4), avg(m4), min(m4), max(m4), count(m5), sum(m5), avg(m5), min(m5), max(m5), count(m6), sum(m6), avg(m6), min(m6), max(m6), count(m7), sum(m7), avg(m7), min(m7), max(m7), count(m8), sum(m8), avg(m8), min(m8), max(m8), count(m9), sum(m9), avg(m9), min(m9), max(m9), count(m10), sum(m10), avg(m10), min(m10), max(m10), count(m11), sum(m11), avg(m11), min(m11), max(m11), count(m12), sum(m12), avg(m12), min(m12), max(m12), count(m13), sum(m13), avg(m13), s.scope_id, min(m13), max(m13), count(m14), sum(m14), min(m14), max(m14) FROM wide_facts f JOIN scope_pairs s ON s.entity_id = f.entity_id WHERE s.scope_id = 1 GROUP BY s.scope_id'
SELECT jsonb_path_exists(pg_temp.plan_of(:'q_c4_tail'), '$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")') AS c4_summary_plan,
       pg_temp.same(:'q_c4_tail') AS c4_summary_parity;

-- C4 with GROUP BY s.scope_id, date_trunc('month', event_ts) + 66 distinct aggs
\set q_c4_month 'SELECT s.scope_id, date_trunc(''month'', f.event_ts) AS mo, count(*), count(m1), sum(m1), avg(m1), min(m1), max(m1), count(m2), sum(m2), avg(m2), min(m2), max(m2), count(m3), sum(m3), avg(m3), min(m3), max(m3), count(m4), sum(m4), avg(m4), min(m4), max(m4), count(m5), sum(m5), avg(m5), min(m5), max(m5), count(m6), sum(m6), avg(m6), min(m6), max(m6), count(m7), sum(m7), avg(m7), min(m7), max(m7), count(m8), sum(m8), avg(m8), min(m8), max(m8), count(m9), sum(m9), avg(m9), min(m9), max(m9), count(m10), sum(m10), avg(m10), min(m10), max(m10), count(m11), sum(m11), avg(m11), min(m11), max(m11), count(m12), sum(m12), avg(m12), min(m12), max(m12), count(m13), sum(m13), avg(m13), min(m13), max(m13) FROM wide_facts f JOIN scope_pairs s ON s.entity_id = f.entity_id WHERE s.scope_id = 1 GROUP BY s.scope_id, date_trunc(''month'', f.event_ts) ORDER BY 1, 2'
SELECT jsonb_path_exists(pg_temp.plan_of(:'q_c4_month'), '$.**."Custom Plan Provider" ? (@ == "Sift Scope Summary")') AS c4_month_plan,
       pg_temp.same(:'q_c4_month') AS c4_month_parity;

-- C4 on Sift Scope Scan (extra filter prevents summary) with 66 aggs + date_trunc('month', event_ts)
\set q_c4_scan 'SELECT date_trunc(''month'', f.event_ts) AS mo, count(*), count(m1), sum(m1), avg(m1), min(m1), max(m1), count(m2), sum(m2), avg(m2), min(m2), max(m2), count(m3), sum(m3), avg(m3), min(m3), max(m3), count(m4), sum(m4), avg(m4), min(m4), max(m4), count(m5), sum(m5), avg(m5), min(m5), max(m5), count(m6), sum(m6), avg(m6), min(m6), max(m6), count(m7), sum(m7), avg(m7), min(m7), max(m7), count(m8), sum(m8), avg(m8), min(m8), max(m8), count(m9), sum(m9), avg(m9), min(m9), max(m9), count(m10), sum(m10), avg(m10), min(m10), max(m10), count(m11), sum(m11), avg(m11), min(m11), max(m11), count(m12), sum(m12), avg(m12), min(m12), max(m12), count(m13), sum(m13), avg(m13), min(m13), max(m13) FROM wide_facts f JOIN scope_pairs s ON s.entity_id = f.entity_id WHERE s.scope_id = 1 AND f.extra > 0 GROUP BY date_trunc(''month'', f.event_ts) ORDER BY 1'
SELECT jsonb_path_exists(pg_temp.plan_of(:'q_c4_scan'), '$.**."Custom Plan Provider" ? (@ == "Sift Scope Scan")') AS c4_scan_plan,
       pg_temp.same(:'q_c4_scan') AS c4_scan_parity;

-- =========================================================================
-- 2. T3-12: High-multiplicity scope_id = ANY(...) on Sift Scope Scan
--    Covers COUNT(*), COUNT(x), SUM/AVG (int, float8, numeric+NaN), MIN/MAX (int, text),
--    COUNT(DISTINCT), and FILTER clause, both ungrouped and grouped.
-- =========================================================================
\set scopes100 'ARRAY[2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63,64,65,66,67,68,69,70,71,72,73,74,75,76,77,78,79,80,81,82,83,84,85,86,87,88,89,90,91,92,93,94,95,96,97,98,99,100,101]'
\set q_t312_ungrouped 'SELECT count(*), count(f.m1), sum(f.m1), round(avg(f.m1), 6), round(sum(f.m14)::numeric, 6), round(avg(f.m14)::numeric, 6), sum(f.n1), avg(f.n1), count(f.n1), min(f.m2), max(f.m2), min(f.code), max(f.code), count(DISTINCT f.m1), count(*) FILTER (WHERE f.m1 > 5) FROM wide_facts f JOIN scope_pairs s ON s.entity_id = f.entity_id WHERE s.scope_id = ANY(' :scopes100 ') AND f.extra > 0'
SELECT jsonb_path_exists(pg_temp.plan_of(:'q_t312_ungrouped'), '$.**."Custom Plan Provider" ? (@ == "Sift Scope Scan")') AS t312_plan,
       jsonb_path_exists(pg_temp.plan_of(:'q_t312_ungrouped'), '$.**."Scope Source" ? (@ == "Member scan")') AS t312_member_scan,
       pg_temp.same(:'q_t312_ungrouped') AS t312_ungrouped_parity;

\set q_t312_grouped 'SELECT f.extra, count(*), count(f.m1), sum(f.m2), round(avg(f.m14)::numeric, 6), sum(f.n1), min(f.m1), max(f.m1), min(f.code), max(f.code), count(DISTINCT f.m1), count(*) FILTER (WHERE f.m2 > 0) FROM wide_facts f JOIN scope_pairs s ON s.entity_id = f.entity_id WHERE s.scope_id = ANY(' :scopes100 ') AND f.extra > 0 GROUP BY f.extra ORDER BY f.extra'
-- grouped, the aggregate scan routed by the scope prices below the member scan once both pay for the distinct values and the generic states they fold
SELECT jsonb_path_exists(pg_temp.plan_of(:'q_t312_grouped'), '$.**."Scope Route"') AS t312_grouped_routed,
       pg_temp.same(:'q_t312_grouped') AS t312_grouped_parity;

-- =========================================================================
-- 3. T4-14: Partitioned JSONB + scoped + partial-predicate signature cache
-- =========================================================================
CREATE TABLE part_facts (
	id int,
	entity_id int NOT NULL,
	d date NOT NULL,
	grp int,
	val int,
	doc jsonb
) PARTITION BY RANGE (d);

DO $$
DECLARE
	i int;
	d0 date;
	d1 date;
BEGIN
	FOR i IN 0..7 LOOP
		d0 := DATE '2025-01-01' + (i * interval '1 month');
		d1 := DATE '2025-01-01' + ((i + 1) * interval '1 month');
		EXECUTE format('CREATE TABLE part_facts_p%s PARTITION OF part_facts FOR VALUES FROM (%L) TO (%L) WITH (autovacuum_enabled = false)', i, d0, d1);
	END LOOP;
END $$;

INSERT INTO part_facts
SELECT i,
       1 + (i % 40),
       DATE '2025-01-01' + ((i % 240) * interval '1 day'),
       i % 5,
       (i % 30) - 5,
       jsonb_build_object('k', i % 10, 'tag', 't' || (i % 4))
FROM generate_series(1, 2400) i;

DO $$
DECLARE i int;
BEGIN
	FOR i IN 0..7 LOOP
		EXECUTE format('CREATE INDEX part_facts_p%s_col ON part_facts_p%s USING sift_col (id, entity_id, d, grp, val, doc) WITH (paths = ''doc.k int4, doc.tag text'', scope = ''scope_id: entity_id -> scope_pairs(entity_id, scope_id)'', track_changes = ''ctid'')', i, i);
	END LOOP;
END $$;
VACUUM (FREEZE, ANALYZE) part_facts;

-- eight partitions of 300 rows are priced above the normal plan by their opens: the node is forced, the section is about what it answers
SET sift.agg_force = on;
-- 3a. Identical JSONB + scoped partitions hit Sift Aggregate cleanly
\set q_part_jsonb 'SELECT doc->>''tag'' AS tag, count(*), sum((doc->>''k'')::int) FROM part_facts GROUP BY 1 ORDER BY 1'
SELECT jsonb_path_exists(pg_temp.plan_of(:'q_part_jsonb'), '$.**."Custom Plan Provider" ? (@ == "Sift Aggregate")') AS part_jsonb_plan,
       pg_temp.same(:'q_part_jsonb') AS part_jsonb_parity;

-- 3b. Collision safety: change p7 JSONB leaf type (int4 -> int8) -> must not collide
DROP INDEX part_facts_p7_col;
CREATE INDEX part_facts_p7_col ON part_facts_p7 USING sift_col (id, entity_id, d, grp, val, doc)
	WITH (paths = 'doc.k int8, doc.tag text', scope = 'scope_id: entity_id -> scope_pairs(entity_id, scope_id)');
SELECT pg_temp.same(:'q_part_jsonb') AS part_jsonb_diff_type_parity;

-- 3c. Collision safety: mismatched scope on one partition (p7 drops scope) -> exact parity
DROP INDEX part_facts_p7_col;
CREATE INDEX part_facts_p7_col ON part_facts_p7 USING sift_col (id, entity_id, d, grp, val, doc)
	WITH (paths = 'doc.k int4, doc.tag text', track_changes = 'ctid');
SELECT pg_temp.same(:'q_part_jsonb') AS part_scope_diff_parity;

-- 3d. Collision safety: partial indexes (indpred) mismatch across partitions -> exact parity
DO $$
DECLARE i int;
BEGIN
	FOR i IN 0..7 LOOP
		EXECUTE format('DROP INDEX part_facts_p%s_col', i);
		EXECUTE format('CREATE INDEX part_facts_p%s_col ON part_facts_p%s USING sift_col (id, entity_id, d, grp, val, doc) WITH (paths = ''doc.k int4, doc.tag text'') WHERE val > 0', i, i);
	END LOOP;
END $$;
\set q_part_pred 'SELECT doc->>''tag'' AS tag, count(*), sum(val) FROM part_facts WHERE val > 0 GROUP BY 1 ORDER BY 1'
SELECT pg_temp.same(:'q_part_pred') AS part_pred_same_parity;

DROP INDEX part_facts_p7_col;
CREATE INDEX part_facts_p7_col ON part_facts_p7 USING sift_col (id, entity_id, d, grp, val, doc)
	WITH (paths = 'doc.k int4, doc.tag text') WHERE val > 10;
SELECT pg_temp.same(:'q_part_pred') AS part_pred_diff_parity;
RESET sift.agg_force;

-- =========================================================================
-- 4. T4-15: Scope Scan uses estimate_num_groups() instead of hardcoded 1000
-- =========================================================================
\set q_t415 'SELECT f.grp, count(*), sum(f.m1) FROM wide_facts f JOIN scope_pairs s ON s.entity_id = f.entity_id WHERE s.scope_id = 200 AND f.extra > 0 GROUP BY f.grp'
SELECT jsonb_path_exists(pg_temp.plan_of(:'q_t415'), '$.**."Custom Plan Provider" ? (@ == "Sift Scope Scan")') AS t415_scan_plan,
       (jsonb_path_query_first(pg_temp.plan_of(:'q_t415'), '$.** ? (@."Custom Plan Provider" == "Sift Scope Scan")."Plan Rows"'))::int > 1000 AS t415_groups_gt_1000,
       pg_temp.same(:'q_t415' || ' ORDER BY f.grp') AS t415_parity;

DROP TABLE part_facts, wide_facts, scope_pairs;
