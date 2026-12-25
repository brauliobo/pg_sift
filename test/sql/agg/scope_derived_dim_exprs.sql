-- Track 10G-B: O(1) Sift Scope Summary for Derived Dimension Expressions
--   P1: CASE WHEN f.seg IS NOT NULL THEN jsonb_build_object(...) ELSE NULL END (text dim + NULLs)
--   P2: CASE WHEN f.src_id IN (SELECT id FROM t_ref_src) THEN jsonb_build_object(...) ELSE NULL END
--       (hashed ANY_SUBLINK SubPlan + many-to-one collapse of src_id=3,4 to NULL)
--   P3: CASE WHEN (f.doc ->> 'lang') IS NOT NULL THEN jsonb_build_object(...) ELSE NULL END
--   P4: live overlay (DML + pair edits), rescan / PARAM_EXTERN, and rollup + WHERE filter
--   N1: many-to-one collapse merges additive aggs without duplicate output rows
--   N2: many-to-one collapse with COUNT(DISTINCT entity_id) falls back cleanly (exact PG parity)
--   N3: raising derived expression falls back cleanly (exact PG parity)
--   N4: volatile derived expression falls back cleanly (exact PG parity)
--   N5: multi-dim derived expression runs on stored summary; non-dim expression falls back cleanly (exact PG parity)
\set ON_ERROR_STOP on
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE FUNCTION pg_temp.check_10g(case_name text, idx regclass, q text, expect text)
RETURNS TABLE (test_case text, ok boolean) LANGUAGE plpgsql AS $$
DECLARE
	p text;
	plan text := '';
	a text;
	b text;
	f2 boolean;
	plan_ok boolean;
BEGIN
	SELECT format_major = 2 INTO f2 FROM sift.status(idx::text) LIMIT 1;
	SET LOCAL sift.enable_agg = on;
	FOR p IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, SUMMARY OFF, TIMING OFF) ' || q LOOP
		plan := plan || p || E'\n';
	END LOOP;
	EXECUTE 'SELECT string_agg(x::text, ''|'' ORDER BY x::text) FROM (' || q || ') x' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT string_agg(x::text, ''|'' ORDER BY x::text) FROM (' || q || ') x' INTO b;
	plan_ok := CASE
		WHEN NOT f2 THEN true
		WHEN expect = 'stored' THEN
			plan LIKE '%Custom Scan (Sift Scope Summary)%Scope Source: Stored summary%'
			AND plan LIKE '%Summary Coverage: Current%'
		WHEN expect = 'overlay' THEN
			plan LIKE '%Custom Scan (Sift Scope Summary)%Scope Source: Stored summary%'
			AND plan LIKE '%Summary Coverage: Corrected with changes%'
		WHEN expect = 'fallback' THEN
			plan NOT LIKE '%Scope Source: Stored summary%'
		WHEN expect = 'parity' THEN
			true
		ELSE false
	END;
	test_case := case_name;
	ok := (a IS NOT DISTINCT FROM b) AND plan_ok;
	RETURN NEXT;
END $$;

CREATE TABLE t_gm_10g (
	group_id int NOT NULL,
	entity_id int NOT NULL,
	deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX t_gm_10g_active ON t_gm_10g (entity_id, group_id) WHERE deleted_at IS NULL;
CREATE INDEX t_gm_10g_journal ON t_gm_10g USING sift_col (entity_id, group_id)
	WITH (track_changes = 'ctid') WHERE deleted_at IS NULL;
INSERT INTO t_gm_10g VALUES (10, 1, NULL), (10, 2, NULL), (10, 3, NULL), (20, 4, NULL);

CREATE TABLE t_ref_src_10g (id int PRIMARY KEY) WITH (autovacuum_enabled = false);
INSERT INTO t_ref_src_10g VALUES (1), (2);

CREATE TABLE t_ref_empty_10g (id int PRIMARY KEY) WITH (autovacuum_enabled = false);

CREATE TABLE t_facts_10g (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	src_id int NOT NULL,
	seg text,
	event_date date NOT NULL,
	deleted_at timestamp,
	val float8,
	doc jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO t_facts_10g
SELECT
	g,
	1 + ((g - 1) % 4),
	1 + ((g - 1) % 4),
	CASE (g % 4) WHEN 0 THEN 's0' WHEN 1 THEN 's1' WHEN 2 THEN 's2' ELSE NULL END,
	DATE '2025-01-01' + ((g * 7) % 360),
	CASE WHEN g % 250 = 0 THEN TIMESTAMP '2025-06-01 00:00:00' ELSE NULL END,
	(5.0 + (g % 6))::float8,
	CASE WHEN g % 5 = 0 THEN NULL
	     WHEN g % 3 = 2 THEN '{}'::jsonb
	     ELSE jsonb_build_object('lang', CASE (g % 3) WHEN 0 THEN 'en' ELSE 'es' END)
	END
FROM generate_series(1, 12000) g;

VACUUM (FREEZE, ANALYZE) t_gm_10g, t_ref_src_10g, t_ref_empty_10g, t_facts_10g;

CREATE INDEX t_facts_10g_sift ON t_facts_10g USING sift_col
	(id, entity_id, src_id, seg, event_date, deleted_at, val, doc)
WITH (
	key_order = 'entity_id, event_date',
	paths = 'doc.lang text',
	track_changes = 'ctid',
	scope = 'group_id: entity_id -> t_gm_10g(entity_id, group_id) using t_gm_10g_active max_multiplicity(3)'
);

-- P1: Derived jsonb_build_object over low-card text dim f.seg (with NULLs)
SELECT * FROM pg_temp.check_10g('P1_seg_jsonb_build_object', 't_facts_10g_sift', $q$
	SELECT CASE WHEN f.seg IS NOT NULL THEN jsonb_build_object('value', f.seg, 'type', 'seg') ELSE NULL END AS dim,
	       count(*), count(f.val), round(avg(f.val)::numeric, 6), round(sum(f.val)::numeric, 4),
	       min(f.val), max(f.val), count(DISTINCT f.id)
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1 NULLS LAST
$q$, 'stored');

-- P2: Hashed ANY_SUBLINK SubPlan where src_id=3 and src_id=4 both collapse to NULL
SELECT * FROM pg_temp.check_10g('P2_subplan_in_ref_collapse_null', 't_facts_10g_sift', $q$
	SELECT CASE WHEN f.src_id IN (SELECT id FROM t_ref_src_10g) THEN jsonb_build_object('id', f.src_id, 'type', 'src') ELSE NULL END AS dim,
	       count(*), count(f.val), round(avg(f.val)::numeric, 6), round(sum(f.val)::numeric, 4),
	       min(f.val), max(f.val)
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1 NULLS LAST
$q$, 'stored');

-- P2b: Empty reference table -> all groups collapse to a single NULL group
SELECT * FROM pg_temp.check_10g('P2b_subplan_empty_ref_all_null', 't_facts_10g_sift', $q$
	SELECT CASE WHEN f.src_id IN (SELECT id FROM t_ref_empty_10g) THEN jsonb_build_object('id', f.src_id, 'type', 'src') ELSE NULL END AS dim,
	       count(*), round(avg(f.val)::numeric, 6)
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1 NULLS LAST
$q$, 'stored');

-- P2c: 3VL NULL in reference table (NOT IN / IN semantics)
CREATE TABLE t_ref_null_10g (id int) WITH (autovacuum_enabled = false);
INSERT INTO t_ref_null_10g VALUES (1), (NULL);
ANALYZE t_ref_null_10g;

SELECT * FROM pg_temp.check_10g('P2c_subplan_null_in_ref_3vl', 't_facts_10g_sift', $q$
	SELECT CASE WHEN f.src_id IN (SELECT id FROM t_ref_null_10g) THEN jsonb_build_object('id', f.src_id, 'type', 'src') ELSE NULL END AS dim,
	       count(*), round(avg(f.val)::numeric, 6)
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1 NULLS LAST
$q$, 'stored');

-- P3: Derived jsonb_build_object over shredded JSONB scalar dim f.doc ->> 'lang'
SELECT * FROM pg_temp.check_10g('P3_doc_lang_jsonb_build_object', 't_facts_10g_sift', $q$
	SELECT CASE WHEN (f.doc ->> 'lang') IS NOT NULL THEN jsonb_build_object('value', f.doc ->> 'lang', 'type', 'lang') ELSE NULL END AS dim,
	       count(*), round(avg(f.val)::numeric, 6), min(f.val), max(f.val)
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1 NULLS LAST
$q$, 'stored');

-- P3b: Derived expression combined with WHERE dim filter and month grouping
SELECT * FROM pg_temp.check_10g('P3b_derived_with_where_and_month', 't_facts_10g_sift', $q$
	SELECT date_trunc('month', f.event_date) AS m,
	       CASE WHEN f.src_id IN (SELECT id FROM t_ref_src_10g) THEN 'known' ELSE 'other' END AS dim,
	       count(*), round(avg(f.val)::numeric, 6)
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.src_id <> 2
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30'
	GROUP BY 1, 2
	ORDER BY 1, 2
$q$, 'stored');

-- P4: Prepared statement with PARAM_EXTERN inside derived expression + multiple executions (rescan)
PREPARE p_derived_10g(text) AS
SELECT CASE WHEN f.seg = $1 THEN 'match' ELSE 'other' END AS dim,
       count(*), round(avg(f.val)::numeric, 6)
FROM t_facts_10g f
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
GROUP BY 1
ORDER BY 1;

BEGIN;
SET LOCAL sift.enable_agg = on;
EXECUTE p_derived_10g('s0');
EXECUTE p_derived_10g('s1');
SET LOCAL sift.enable_agg = off;
EXECUTE p_derived_10g('s0');
EXECUTE p_derived_10g('s1');
COMMIT;
DEALLOCATE p_derived_10g;

-- N1: Adversarial many-to-one collapse (src_id IN (1, 2) -> 'A' else 'B') merges additive aggs
SELECT * FROM pg_temp.check_10g('N1_many_to_one_collapse_merge', 't_facts_10g_sift', $q$
	SELECT CASE WHEN f.src_id IN (1, 2) THEN 'A' ELSE 'B' END AS dim,
	       count(*), round(avg(f.val)::numeric, 6), round(sum(f.val)::numeric, 4),
	       min(f.val), max(f.val)
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1
$q$, 'stored');

-- N2: Adversarial many-to-one collapse with COUNT(DISTINCT entity_id) -> MUST fall back (no overcount)
SELECT * FROM pg_temp.check_10g('N2_many_to_one_count_distinct_entity_fallback', 't_facts_10g_sift', $q$
	SELECT CASE WHEN f.src_id IN (SELECT id FROM t_ref_src_10g) THEN jsonb_build_object('id', f.src_id, 'type', 'src') ELSE NULL END AS dim,
	       count(DISTINCT f.entity_id), count(*)
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1 NULLS LAST
$q$, 'fallback');

SELECT * FROM pg_temp.check_10g('N2b_many_to_one_AB_count_distinct_entity_fallback', 't_facts_10g_sift', $q$
	SELECT CASE WHEN f.src_id IN (1, 2) THEN 'A' ELSE 'B' END AS dim,
	       count(DISTINCT f.entity_id), count(*)
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1
$q$, 'fallback');

-- N3: Adversarial raising derived expression -> MUST fail closed (fallback) with exact PG parity
SELECT * FROM pg_temp.check_10g('N3_raising_expr_fallback', 't_facts_10g_sift', $q$
	SELECT (1 / (f.src_id - 10))::text AS dim, count(*)
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1
$q$, 'fallback');

-- N4: Adversarial volatile expression -> MUST fail closed (fallback) with exact PG parity
SELECT * FROM pg_temp.check_10g('N4_volatile_expr_fallback', 't_facts_10g_sift', $q$
	SELECT CASE WHEN f.seg IS NOT NULL THEN f.seg || '_' || (random() < 2)::text ELSE NULL END AS dim, count(*)
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1 NULLS LAST
$q$, 'fallback');

-- N5: Multi-dim derived expression runs on stored summary (18d1d0a820); non-dim column MUST fail closed (fallback)
SELECT * FROM pg_temp.check_10g('N5_multi_dim_col_stored', 't_facts_10g_sift', $q$
	SELECT jsonb_build_object('seg', f.seg, 'src', f.src_id) AS dim, count(*)
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1
$q$, 'stored');

SELECT * FROM pg_temp.check_10g('N5b_non_dim_col_fallback', 't_facts_10g_sift', $q$
	SELECT jsonb_build_object('seg', f.seg, 'val', f.val) AS dim, count(*)
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1
$q$, 'fallback');

-- P4b: Live DML overlay (INSERT, DELETE, pair edit) parity
INSERT INTO t_facts_10g VALUES
	(12001, 2, 1, 's0', DATE '2025-08-10', NULL, 9.5, '{"lang":"en"}'::jsonb),
	(12002, 4, 3, 's2', DATE '2025-08-11', NULL, 8.5, '{"lang":"es"}'::jsonb);
DELETE FROM t_facts_10g WHERE id IN (1, 2);
UPDATE t_gm_10g SET group_id = 10 WHERE entity_id = 4;

SELECT * FROM pg_temp.check_10g('P4_overlay_seg', 't_facts_10g_sift', $q$
	SELECT CASE WHEN f.seg IS NOT NULL THEN jsonb_build_object('value', f.seg, 'type', 'seg') ELSE NULL END AS dim,
	       count(*), round(avg(f.val)::numeric, 6)
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1 NULLS LAST
$q$, 'overlay');

SELECT * FROM pg_temp.check_10g('P4_overlay_subplan', 't_facts_10g_sift', $q$
	SELECT CASE WHEN f.src_id IN (SELECT id FROM t_ref_src_10g) THEN jsonb_build_object('id', f.src_id, 'type', 'src') ELSE NULL END AS dim,
	       count(*), round(avg(f.val)::numeric, 6)
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1 NULLS LAST
$q$, 'overlay');

SELECT * FROM pg_temp.check_10g('P4_overlay_doc_lang', 't_facts_10g_sift', $q$
	SELECT CASE WHEN (f.doc ->> 'lang') IS NOT NULL THEN jsonb_build_object('value', f.doc ->> 'lang', 'type', 'lang') ELSE NULL END AS dim,
	       count(*), round(avg(f.val)::numeric, 6)
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1 NULLS LAST
$q$, 'overlay');

-- P4c: Rolled-back DML MVCC parity + post-rollback overlay
BEGIN;
INSERT INTO t_facts_10g VALUES (12003, 1, 2, 's1', DATE '2025-08-12', NULL, 7.5, '{"lang":"en"}'::jsonb);
DELETE FROM t_facts_10g WHERE id = 3;
SELECT * FROM pg_temp.check_10g('P4c_tx_mvcc_parity', 't_facts_10g_sift', $q$
	SELECT CASE WHEN f.seg IS NOT NULL THEN jsonb_build_object('value', f.seg, 'type', 'seg') ELSE NULL END AS dim,
	       count(*), round(avg(f.val)::numeric, 6)
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1 NULLS LAST
$q$, 'parity');
ROLLBACK;

SELECT * FROM pg_temp.check_10g('P4d_post_rollback_overlay', 't_facts_10g_sift', $q$
	SELECT CASE WHEN f.seg IS NOT NULL THEN jsonb_build_object('value', f.seg, 'type', 'seg') ELSE NULL END AS dim,
	       count(*), round(avg(f.val)::numeric, 6)
	FROM t_facts_10g f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10g WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1 NULLS LAST
$q$, 'overlay');

DROP TABLE t_facts_10g, t_ref_null_10g, t_ref_empty_10g, t_ref_src_10g, t_gm_10g CASCADE;
RESET TimeZone;
