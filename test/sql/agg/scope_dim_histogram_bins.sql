-- Track 10G-C: Optional Per-Dimension Histogram Bins (SIFT_SCUBE_DIM_BINS / SiftScopeGroupBins)
--   P1: Derived dim collapsing src_id = 3,4 to NULL with bin FILTERs (>= 8.0, < 6.0, mid, <= 6.0, = 6.0, = 8.0, IS NULL, IS NOT NULL, OR, SUM CASE)
--   P2: Dimension filters (f.src_id = 1, doc->>'lang' = 'en', jsonb_path_exists) with bin FILTERs -> Stored summary
--   P3: Dimension GROUP BY (f.doc->>'lang', f.src_id + doc->>'lang' rollup) with bin FILTERs -> Stored summary + parity
--   P4: map_each + dim GROUP BY / filter + map & non-map bin FILTERs -> Stored summary
--   P5: GROUP BY month + dim + bin FILTERs -> Stored summary
--   N1: Live DELETE + UPDATE + INSERT + pair edit overlay parity (Stored summary, Corrected with changes)
--   N2: Non-bucketed index (!dim_bins) and off-cut filter fallback parity
--   N3: Non-bin dim query on bucketed index parity + Stored summary
--   Neon F1: map_each GROUP BY f.entity_id (by_member) emits real member ids
--   Neon F3: non-map COUNT(DISTINCT f.entity_id) FILTER (WHERE f.val IS NOT NULL) with dim GROUP BY & map_each falls back cleanly
--   Neon F4: >32 aggs with dim+bin & map_each (no shift UB)
\set ON_ERROR_STOP on
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE FUNCTION pg_temp.check_10gc(case_name text, idx regclass, q text, expect text)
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
	EXECUTE 'SELECT coalesce(string_agg(x::text, ''|'' ORDER BY x::text), '''') FROM (' || q || ') x' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT coalesce(string_agg(x::text, ''|'' ORDER BY x::text), '''') FROM (' || q || ') x' INTO b;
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

CREATE TABLE t_gm_10gc (
	group_id int NOT NULL,
	entity_id int NOT NULL,
	deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX t_gm_10gc_active ON t_gm_10gc (entity_id, group_id) WHERE deleted_at IS NULL;
CREATE INDEX t_gm_10gc_journal ON t_gm_10gc USING sift_col (entity_id, group_id)
	WITH (track_changes = 'ctid') WHERE deleted_at IS NULL;
INSERT INTO t_gm_10gc VALUES (10, 1, NULL), (10, 2, NULL), (10, 3, NULL), (20, 4, NULL);

CREATE TABLE t_ref_src_10gc (id int PRIMARY KEY) WITH (autovacuum_enabled = false);
INSERT INTO t_ref_src_10gc VALUES (1), (2);

CREATE TABLE t_facts_10gc (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	src_id int NOT NULL,
	seg text,
	event_date date NOT NULL,
	deleted_at timestamp,
	val float8,
	doc jsonb,
	notes jsonb,
	metrics jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO t_facts_10gc
SELECT
	g,
	1 + ((g - 1) % 4),
	1 + ((g - 1) % 4),
	CASE (g % 4) WHEN 0 THEN 's0' WHEN 1 THEN 's1' WHEN 2 THEN 's2' ELSE NULL END,
	DATE '2025-01-01' + ((g * 7) % 360),
	NULL,
	CASE WHEN g % 17 = 0 THEN NULL ELSE (5.0 + (g % 6))::float8 END,
	CASE WHEN g % 3 = 2 THEN '{}'::jsonb
	     ELSE jsonb_build_object('lang', CASE (g % 3) WHEN 0 THEN 'en' ELSE 'es' END)
	END,
	CASE (g % 3) WHEN 0 THEN '[{"kind":"mgr"}]'::jsonb ELSE '[]'::jsonb END,
	jsonb_build_object('score', (5.0 + (g % 6))::float8, 'lat', (4.0 + (g % 7))::float8)
FROM generate_series(1, 12000) g;

VACUUM (FREEZE, ANALYZE) t_gm_10gc, t_ref_src_10gc, t_facts_10gc;

CREATE INDEX t_facts_10gc_sift ON t_facts_10gc USING sift_col
	(id, entity_id, src_id, seg, event_date, deleted_at, val, doc, notes, metrics)
WITH (
	key_order = 'entity_id, event_date',
	paths = 'doc.lang text, notes[]{kind text}, metrics.* float8',
	buckets = 'val: [6.0, 8.0]; metrics.*: [6.0, 8.0]',
	track_changes = 'ctid',
	scope = 'group_id: entity_id -> t_gm_10gc(entity_id, group_id) using t_gm_10gc_active max_multiplicity(3)'
);

-- P1: Derived dim collapsing src_id = 3,4 to NULL with bin FILTERs & CASE counts
SELECT * FROM pg_temp.check_10gc('P1_derived_bins', 't_facts_10gc_sift', $q$
	SELECT CASE WHEN f.src_id IN (SELECT id FROM t_ref_src_10gc) THEN jsonb_build_object('id', f.src_id, 'type', 'src') ELSE NULL END AS dim,
	       count(*), round(avg(f.val)::numeric, 6),
	       count(f.id) FILTER (WHERE f.val >= 8.0) AS hi,
	       count(f.id) FILTER (WHERE f.val < 6.0) AS lo,
	       count(f.id) FILTER (WHERE f.val > 6.0 AND f.val < 8.0) AS mid,
	       count(f.id) FILTER (WHERE f.val <= 6.0) AS le6,
	       count(f.id) FILTER (WHERE f.val = 6.0) AS eq6,
	       count(f.id) FILTER (WHERE f.val = 8.0) AS eq8,
	       count(f.id) FILTER (WHERE f.val IS NULL) AS nul,
	       count(f.id) FILTER (WHERE f.val < 6.0 OR f.val > 8.0) AS outer_cnt,
	       sum(CASE WHEN f.val >= 8.0 THEN 1 ELSE 0 END) AS case_hi
	FROM t_facts_10gc f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10gc WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1 NULLS LAST
$q$, 'stored');

-- P2: Dimension filters (jsonb_path_exists, f.src_id = 1, doc->>'lang' = 'en') with bin FILTERs
SELECT * FROM pg_temp.check_10gc('P2a_arr_exists_bins', 't_facts_10gc_sift', $q$
	SELECT count(*), round(avg(f.val)::numeric, 6),
	       count(f.id) FILTER (WHERE f.val >= 8.0) AS hi,
	       count(f.id) FILTER (WHERE f.val < 6.0) AS lo,
	       count(f.id) FILTER (WHERE f.val IS NULL) AS nul
	FROM t_facts_10gc f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10gc WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	  AND jsonb_path_exists(f.notes, '$[*] ? (@.kind == "mgr")')
$q$, 'stored');

SELECT * FROM pg_temp.check_10gc('P2b_src_eq1_bins', 't_facts_10gc_sift', $q$
	SELECT count(*), round(avg(f.val)::numeric, 6),
	       count(*) FILTER (WHERE f.val >= 8.0) AS hi,
	       count(*) FILTER (WHERE f.val < 6.0) AS lo
	FROM t_facts_10gc f
	JOIN t_gm_10gc g ON g.entity_id = f.entity_id
	WHERE f.deleted_at IS NULL AND g.deleted_at IS NULL AND g.group_id = 10
	  AND f.src_id = 1
$q$, 'stored');

SELECT * FROM pg_temp.check_10gc('P2c_lang_en_bins', 't_facts_10gc_sift', $q$
	SELECT count(*), round(avg(f.val)::numeric, 6),
	       count(*) FILTER (WHERE f.val >= 8.0) AS hi,
	       count(*) FILTER (WHERE f.val IS NULL) AS nul
	FROM t_facts_10gc f
	JOIN t_gm_10gc g ON g.entity_id = f.entity_id
	WHERE f.deleted_at IS NULL AND g.deleted_at IS NULL AND g.group_id = 10
	  AND (f.doc ->> 'lang') = 'en'
$q$, 'stored');

-- P3: GROUP BY doc->>'lang' & rollup src_id x doc->>'lang' with bin FILTERs
SELECT * FROM pg_temp.check_10gc('P3a_group_lang_bins', 't_facts_10gc_sift', $q$
	SELECT f.doc ->> 'lang' AS lang, count(*), round(avg(f.val)::numeric, 6),
	       count(f.id) FILTER (WHERE f.val >= 8.0) AS hi,
	       count(f.id) FILTER (WHERE f.val < 6.0) AS lo
	FROM t_facts_10gc f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10gc WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
$q$, 'stored');

SELECT * FROM pg_temp.check_10gc('P3b_group_lang_filtered_parity', 't_facts_10gc_sift', $q$
	SELECT f.doc ->> 'lang' AS lang, count(*), round(avg(f.val)::numeric, 6),
	       count(f.id) FILTER (WHERE f.val >= 8.0) AS hi,
	       count(f.id) FILTER (WHERE f.val < 6.0) AS lo
	FROM t_facts_10gc f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10gc WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	  AND (f.doc ->> 'lang') = 'en'
	GROUP BY 1
$q$, 'parity');

-- P4: map_each + dim + map/non-map bin FILTERs
SELECT * FROM pg_temp.check_10gc('P4_map_each_dim_bins', 't_facts_10gc_sift', $q$
	SELECT f.seg, m.k, count(*),
	       count(*) FILTER (WHERE m.v::float8 >= 8.0) AS m_hi,
	       count(*) FILTER (WHERE m.v::float8 < 6.0) AS m_lo,
	       count(*) FILTER (WHERE f.val >= 8.0) AS v_hi,
	       count(*) FILTER (WHERE f.val IS NULL) AS v_nul
	FROM t_facts_10gc f
	JOIN t_gm_10gc g ON g.entity_id = f.entity_id
	CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL AND g.deleted_at IS NULL AND g.group_id = 10
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1, 2
$q$, 'stored');

-- P5: GROUP BY month + dim + bin FILTERs
SELECT * FROM pg_temp.check_10gc('P5_month_dim_bins', 't_facts_10gc_sift', $q$
	SELECT date_trunc('month', f.event_date)::date AS mo, f.seg,
	       count(*),
	       count(*) FILTER (WHERE f.val >= 8.0) AS hi,
	       count(*) FILTER (WHERE f.val < 6.0) AS lo
	FROM t_facts_10gc f
	JOIN t_gm_10gc g ON g.entity_id = f.entity_id
	WHERE f.deleted_at IS NULL AND g.deleted_at IS NULL AND g.group_id = 10
	  AND f.event_date >= '2025-01-01' AND f.event_date < '2025-04-01'
	GROUP BY 1, 2
$q$, 'stored');

-- N3: Non-bin dim query on bucketed index skips GroupBins in RAM cleanly
SELECT * FROM pg_temp.check_10gc('N3_nonbin_dim_stored', 't_facts_10gc_sift', $q$
	SELECT f.seg, count(*), round(avg(f.val)::numeric, 6), min(f.val), max(f.val)
	FROM t_facts_10gc f
	JOIN t_gm_10gc g ON g.entity_id = f.entity_id
	WHERE f.deleted_at IS NULL AND g.deleted_at IS NULL AND g.group_id = 10
	GROUP BY 1
$q$, 'stored');

-- Neon Finding 1: map_each GROUP BY f.entity_id (by_member) emits actual member ids
SELECT * FROM pg_temp.check_10gc('Neon_F1_map_each_by_member', 't_facts_10gc_sift', $q$
	SELECT f.entity_id, left(m.k, 1) AS mk, count(DISTINCT f.entity_id) AS de, count(*) AS cnt
	FROM t_facts_10gc f
	JOIN t_gm_10gc g ON g.entity_id = f.entity_id
	CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL AND g.deleted_at IS NULL AND g.group_id = 10
	GROUP BY 1, 2
$q$, 'stored');

-- Neon Finding 3: non-map COUNT(DISTINCT f.entity_id) FILTER (WHERE f.val IS NOT NULL) with dim GROUP BY & map_each falls back cleanly
SELECT * FROM pg_temp.check_10gc('Neon_F3_nonmap_dist_filter', 't_facts_10gc_sift', $q$
	SELECT f.seg, m.k, count(DISTINCT f.entity_id) FILTER (WHERE f.val IS NOT NULL) AS d_val, count(*) AS cnt
	FROM t_facts_10gc f
	JOIN t_gm_10gc g ON g.entity_id = f.entity_id
	CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL AND g.deleted_at IS NULL AND g.group_id = 10
	GROUP BY 1, 2
$q$, 'fallback');

-- Neon Finding 4: >32 aggs in dim+bin query (no shift UB)
SELECT * FROM pg_temp.check_10gc('Neon_F4_gt32_aggs', 't_facts_10gc_sift', $q$
	SELECT f.seg,
	  count(*) FILTER (WHERE f.val >= 8.0) AS a1, count(*) FILTER (WHERE f.val < 6.0) AS a2,
	  count(*) FILTER (WHERE f.val > 6.0 AND f.val < 8.0) AS a3, count(*) FILTER (WHERE f.val <= 6.0) AS a4,
	  count(*) FILTER (WHERE f.val >= 8.0) AS a5, count(*) FILTER (WHERE f.val < 6.0) AS a6,
	  count(*) FILTER (WHERE f.val > 6.0 AND f.val < 8.0) AS a7, count(*) FILTER (WHERE f.val <= 6.0) AS a8,
	  count(*) FILTER (WHERE f.val >= 8.0) AS a9, count(*) FILTER (WHERE f.val < 6.0) AS a10,
	  count(*) FILTER (WHERE f.val > 6.0 AND f.val < 8.0) AS a11, count(*) FILTER (WHERE f.val <= 6.0) AS a12,
	  count(*) FILTER (WHERE f.val >= 8.0) AS a13, count(*) FILTER (WHERE f.val < 6.0) AS a14,
	  count(*) FILTER (WHERE f.val > 6.0 AND f.val < 8.0) AS a15, count(*) FILTER (WHERE f.val <= 6.0) AS a16,
	  count(*) FILTER (WHERE f.val >= 8.0) AS a17, count(*) FILTER (WHERE f.val < 6.0) AS a18,
	  count(*) FILTER (WHERE f.val > 6.0 AND f.val < 8.0) AS a19, count(*) FILTER (WHERE f.val <= 6.0) AS a20,
	  count(*) FILTER (WHERE f.val >= 8.0) AS a21, count(*) FILTER (WHERE f.val < 6.0) AS a22,
	  count(*) FILTER (WHERE f.val > 6.0 AND f.val < 8.0) AS a23, count(*) FILTER (WHERE f.val <= 6.0) AS a24,
	  count(*) FILTER (WHERE f.val >= 8.0) AS a25, count(*) FILTER (WHERE f.val < 6.0) AS a26,
	  count(*) FILTER (WHERE f.val > 6.0 AND f.val < 8.0) AS a27, count(*) FILTER (WHERE f.val <= 6.0) AS a28,
	  count(*) FILTER (WHERE f.val >= 8.0) AS a29, count(*) FILTER (WHERE f.val < 6.0) AS a30,
	  count(*) FILTER (WHERE f.val > 6.0 AND f.val < 8.0) AS a31, count(*) FILTER (WHERE f.val <= 6.0) AS a32,
	  count(*) FILTER (WHERE f.val >= 8.0) AS a33, count(*) FILTER (WHERE f.val < 6.0) AS a34
	FROM t_facts_10gc f
	JOIN t_gm_10gc g ON g.entity_id = f.entity_id
	WHERE f.deleted_at IS NULL AND g.deleted_at IS NULL AND g.group_id = 10
	GROUP BY 1
$q$, 'stored');

-- N2: Off-cut filter falls back cleanly
SELECT * FROM pg_temp.check_10gc('N2a_off_cut_fallback', 't_facts_10gc_sift', $q$
	SELECT f.seg, count(*) FILTER (WHERE f.val >= 7.0) AS off_cut
	FROM t_facts_10gc f
	JOIN t_gm_10gc g ON g.entity_id = f.entity_id
	WHERE f.deleted_at IS NULL AND g.deleted_at IS NULL AND g.group_id = 10
	GROUP BY 1
$q$, 'fallback');

-- N1: Live DELETE + UPDATE + INSERT + pair edit overlay parity
DELETE FROM t_facts_10gc WHERE id <= 200;
UPDATE t_facts_10gc SET val = 9.0, seg = 's1' WHERE id BETWEEN 201 AND 400;
INSERT INTO t_facts_10gc VALUES
	(12001, 1, 1, 's0', DATE '2025-05-01', NULL, 4.5, '{"lang":"en"}', '[{"kind":"mgr"}]', '{"score":4.5,"lat":9.0}'),
	(12002, 4, 4, 's2', DATE '2025-05-02', NULL, NULL, '{}', '[]', '{"score":8.5,"lat":5.0}');
INSERT INTO t_gm_10gc VALUES (10, 4, NULL);

SELECT * FROM pg_temp.check_10gc('N1a_overlay_derived_bins', 't_facts_10gc_sift', $q$
	SELECT CASE WHEN f.src_id IN (SELECT id FROM t_ref_src_10gc) THEN jsonb_build_object('id', f.src_id, 'type', 'src') ELSE NULL END AS dim,
	       count(*), round(avg(f.val)::numeric, 6),
	       count(f.id) FILTER (WHERE f.val >= 8.0) AS hi,
	       count(f.id) FILTER (WHERE f.val < 6.0) AS lo,
	       count(f.id) FILTER (WHERE f.val IS NULL) AS nul
	FROM t_facts_10gc f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10gc WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1 NULLS LAST
$q$, 'overlay');

SELECT * FROM pg_temp.check_10gc('N1b_overlay_map_each_dim_bins', 't_facts_10gc_sift', $q$
	SELECT f.seg, m.k, count(*),
	       count(*) FILTER (WHERE m.v::float8 >= 8.0) AS m_hi,
	       count(*) FILTER (WHERE f.val < 6.0) AS v_lo
	FROM t_facts_10gc f
	JOIN t_gm_10gc g ON g.entity_id = f.entity_id
	CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL AND g.deleted_at IS NULL AND g.group_id = 10
	GROUP BY 1, 2
$q$, 'overlay');

-- N2b: Index without buckets (!dim_bins) falls back cleanly with exact parity
ALTER INDEX t_facts_10gc_sift RESET (buckets);
REINDEX INDEX t_facts_10gc_sift;
SELECT * FROM pg_temp.check_10gc('N2b_no_buckets_fallback', 't_facts_10gc_sift', $q$
	SELECT f.seg, count(*),
	       count(*) FILTER (WHERE f.val >= 8.0) AS hi,
	       count(*) FILTER (WHERE f.val < 6.0) AS lo
	FROM t_facts_10gc f
	JOIN t_gm_10gc g ON g.entity_id = f.entity_id
	WHERE f.deleted_at IS NULL AND g.deleted_at IS NULL AND g.group_id = 10
	GROUP BY 1
$q$, 'fallback');

-- P6: Multi-granule pure-granule table (>= 10k rows for entity_id=1) preserves SIFT_SCUBE_DIM_BINS via src_cube()
CREATE TABLE t_pure_10gc (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	seg text,
	event_date date NOT NULL,
	deleted_at timestamp,
	val float8
) WITH (autovacuum_enabled = false);
INSERT INTO t_pure_10gc
SELECT g, 1, CASE (g % 3) WHEN 0 THEN 's0' WHEN 1 THEN 's1' ELSE 's2' END,
       DATE '2025-01-01' + (g % 360), NULL, (5.0 + (g % 6))::float8
FROM generate_series(1, 10000) g;
VACUUM (FREEZE, ANALYZE) t_pure_10gc;
CREATE INDEX t_pure_10gc_sift ON t_pure_10gc USING sift_col (id, entity_id, seg, event_date, deleted_at, val)
WITH (
	key_order = 'entity_id, event_date',
	buckets = 'val: [6.0, 8.0]',
	track_changes = 'ctid',
	scope = 'group_id: entity_id -> t_gm_10gc(entity_id, group_id) using t_gm_10gc_active max_multiplicity(3)'
);
SELECT * FROM pg_temp.check_10gc('P6_pure_granule_dim_bins_stored', 't_pure_10gc_sift', $q$
	SELECT f.seg, count(*), round(avg(f.val)::numeric, 6),
	       count(*) FILTER (WHERE f.val >= 8.0) AS hi,
	       count(*) FILTER (WHERE f.val < 6.0) AS lo
	FROM t_pure_10gc f
	JOIN t_gm_10gc g ON g.entity_id = f.entity_id
	WHERE f.deleted_at IS NULL AND g.deleted_at IS NULL AND g.group_id = 10
	GROUP BY 1
	ORDER BY 1
$q$, 'stored');
DROP TABLE t_pure_10gc;

-- P0 w_cur wipe regression: multi-period map_each + ARR_FLAGS dim filter + COUNT(DISTINCT entity_id) + bin FILTER
-- Entity 1 matches ARR_FLAGS in prev year (2024) ONLY; Entity 2 matches in cur year (2025) ONLY.
CREATE TABLE t_wcur_10gc (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	seg text NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamp,
	notes jsonb,
	metrics jsonb
) WITH (autovacuum_enabled = false);
INSERT INTO t_wcur_10gc
SELECT
	g,
	CASE WHEN g <= 1000 THEN 1 ELSE 2 END,
	CASE WHEN g % 2 = 0 THEN 's0' ELSE 's1' END,
	CASE WHEN g <= 1000 THEN DATE '2024-05-01' + (g % 28) ELSE DATE '2025-05-01' + (g % 28) END,
	NULL,
	'[{"kind":"mgr"}]'::jsonb,
	jsonb_build_object('score', (5.0 + (g % 6))::float8)
FROM generate_series(1, 2000) g;
INSERT INTO t_wcur_10gc
SELECT
	2000 + g,
	1,
	CASE WHEN g % 2 = 0 THEN 's0' ELSE 's1' END,
	DATE '2025-05-01' + (g % 28),
	NULL,
	'[]'::jsonb,
	jsonb_build_object('score', (5.0 + (g % 6))::float8)
FROM generate_series(1, 500) g;
VACUUM (FREEZE, ANALYZE) t_wcur_10gc;
CREATE INDEX t_wcur_10gc_sift ON t_wcur_10gc USING sift_col
	(id, entity_id, seg, event_date, deleted_at, notes, metrics)
WITH (
	key_order = 'entity_id, event_date',
	paths = 'notes[]{kind text}, metrics.* float8',
	buckets = 'metrics.*: [6.0, 8.0]',
	track_changes = 'ctid',
	scope = 'group_id: entity_id -> t_gm_10gc(entity_id, group_id) using t_gm_10gc_active max_multiplicity(3)'
);
SELECT * FROM pg_temp.check_10gc('P0_wcur_multiperiod_arr_dist', 't_wcur_10gc_sift', $q$
	WITH periods AS (
		SELECT * FROM (VALUES
			('cur', DATE '2025-01-01', DATE '2025-12-31'),
			('prev', DATE '2024-01-01', DATE '2024-12-31')
		) p(period, d0, d1)
	)
	SELECT p.period, f.seg, m.k,
	       count(DISTINCT f.entity_id) AS de,
	       count(*) FILTER (WHERE m.v::float8 >= 8.0) AS hi
	FROM t_wcur_10gc f
	JOIN t_gm_10gc g ON g.entity_id = f.entity_id
	JOIN periods p ON f.event_date >= p.d0 AND f.event_date <= p.d1
	CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL AND g.deleted_at IS NULL AND g.group_id = 10
	  AND ((f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31')
	    OR (f.event_date >= '2024-01-01' AND f.event_date <= '2024-12-31'))
	  AND jsonb_path_exists(f.notes, '$[*] ? (@.kind == "mgr")')
	GROUP BY 1, 2, 3
	ORDER BY 1, 2, 3
$q$, 'stored');
DROP TABLE t_wcur_10gc;

-- Neon Finding 1 (empty-map member): map_each + GROUP BY entity_id (without GROUP BY map_key) must not emit phantom (NULL, 0) rows
CREATE TABLE t_empty_map_10gc (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	src_id int NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamp,
	metrics jsonb
) WITH (autovacuum_enabled = false);
INSERT INTO t_empty_map_10gc
SELECT g, 1, 1 + (g % 2), DATE '2025-02-01', NULL::timestamp, '{"score": 9.0}'::jsonb FROM generate_series(1, 200) g
UNION ALL
SELECT 200 + g, 2, 1 + (g % 2), DATE '2025-02-01', NULL::timestamp, '{}'::jsonb FROM generate_series(1, 200) g;
VACUUM (FREEZE, ANALYZE) t_empty_map_10gc;
CREATE INDEX t_empty_map_10gc_sift ON t_empty_map_10gc USING sift_col
	(id, entity_id, src_id, event_date, deleted_at, metrics)
WITH (
	key_order = 'entity_id, event_date',
	paths = 'metrics.* float8',
	buckets = 'metrics.*: [6.0, 8.0]',
	track_changes = 'ctid',
	scope = 'group_id: entity_id -> t_gm_10gc(entity_id, group_id) using t_gm_10gc_active max_multiplicity(3)'
);
SELECT * FROM pg_temp.check_10gc('Neon_F1_empty_map_by_member_only', 't_empty_map_10gc_sift', $q$
	SELECT f.entity_id, count(*) AS cnt,
	       count(*) FILTER (WHERE m.v::float8 >= 8.0) AS hi
	FROM t_empty_map_10gc f
	JOIN t_gm_10gc g ON g.entity_id = f.entity_id
	CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL AND g.deleted_at IS NULL AND g.group_id = 10
	GROUP BY 1
	ORDER BY 1
$q$, 'stored');
SELECT * FROM pg_temp.check_10gc('Neon_F1_empty_map_by_member_dimflt', 't_empty_map_10gc_sift', $q$
	SELECT f.entity_id, count(*) AS cnt
	FROM t_empty_map_10gc f
	JOIN t_gm_10gc g ON g.entity_id = f.entity_id
	CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL AND g.deleted_at IS NULL AND g.group_id = 10
	  AND f.src_id = 1
	GROUP BY 1
	ORDER BY 1
$q$, 'parity');
DROP TABLE t_empty_map_10gc;

-- Neon Finding 2: ALTER INDEX ... SET (buckets = ...) without REINDEX + DELETE must not corrupt bin counts or underflow
CREATE TABLE t_alter_bins_10gc (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	seg text NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamp,
	val float8
) WITH (autovacuum_enabled = false);
INSERT INTO t_alter_bins_10gc
SELECT g, 1 + ((g - 1) % 3), CASE (g % 2) WHEN 0 THEN 's0' ELSE 's1' END,
       DATE '2025-03-01' + (g % 30), NULL,
       CASE WHEN g <= 5 THEN 5.5 ELSE (5.0 + (g % 6))::float8 END
FROM generate_series(1, 2000) g;
VACUUM (FREEZE, ANALYZE) t_alter_bins_10gc;
CREATE INDEX t_alter_bins_10gc_sift ON t_alter_bins_10gc USING sift_col
	(id, entity_id, seg, event_date, deleted_at, val)
WITH (
	key_order = 'entity_id, event_date',
	buckets = 'val: [6.0, 8.0]',
	track_changes = 'ctid',
	scope = 'group_id: entity_id -> t_gm_10gc(entity_id, group_id) using t_gm_10gc_active max_multiplicity(3)'
);
ALTER INDEX t_alter_bins_10gc_sift SET (buckets = 'val: [5.0, 9.0]');
DELETE FROM t_alter_bins_10gc WHERE id <= 5;
SELECT * FROM pg_temp.check_10gc('Neon_F2_alter_buckets_ungrouped_oldcuts', 't_alter_bins_10gc_sift', $q$
	SELECT count(*) AS cnt,
	       count(*) FILTER (WHERE f.val >= 8.0) AS hi,
	       count(*) FILTER (WHERE f.val < 6.0) AS lo
	FROM t_alter_bins_10gc f
	JOIN t_gm_10gc g ON g.entity_id = f.entity_id
	WHERE f.deleted_at IS NULL AND g.deleted_at IS NULL AND g.group_id = 10
$q$, 'overlay');
SELECT * FROM pg_temp.check_10gc('Neon_F2_alter_buckets_grouped_oldcuts', 't_alter_bins_10gc_sift', $q$
	SELECT f.seg, count(*) AS cnt,
	       count(*) FILTER (WHERE f.val >= 8.0) AS hi,
	       count(*) FILTER (WHERE f.val < 6.0) AS lo
	FROM t_alter_bins_10gc f
	JOIN t_gm_10gc g ON g.entity_id = f.entity_id
	WHERE f.deleted_at IS NULL AND g.deleted_at IS NULL AND g.group_id = 10
	GROUP BY 1
	ORDER BY 1
$q$, 'overlay');
SELECT * FROM pg_temp.check_10gc('Neon_F2_alter_buckets_grouped_newcuts_fallback', 't_alter_bins_10gc_sift', $q$
	SELECT f.seg, count(*) AS cnt,
	       count(*) FILTER (WHERE f.val >= 9.0) AS hi,
	       count(*) FILTER (WHERE f.val < 5.0) AS lo
	FROM t_alter_bins_10gc f
	JOIN t_gm_10gc g ON g.entity_id = f.entity_id
	WHERE f.deleted_at IS NULL AND g.deleted_at IS NULL AND g.group_id = 10
	GROUP BY 1
	ORDER BY 1
$q$, 'fallback');
DROP TABLE t_alter_bins_10gc;

DROP TABLE t_facts_10gc, t_ref_src_10gc, t_gm_10gc;
RESET TimeZone;
