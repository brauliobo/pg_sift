-- Track 10F: O(1) Sift Scope Summary execution for Sift Two-Level Aggregate over per-fact list aggregates
--   P1: VALUES periods + full aggregate suite (avg/sum/min/max, count, FILTER pol, DISTINCT id + bins, DISTINCT entity)
--       + reordered index columns, LEFT JOIN empty period spine, date_trunc('month', ...), unfiltered deleted_at, empty scope
--   P2: 1D/2D scope dims & rollups, JSON dim doc->>'lang', GROUPING SETS, overlapping disjoint-label periods
--   P3: Live overlay (INSERT w/ JNULL, DELETE DV, pair edits -> Corrected with changes) & L0 flush + VACUUM
--   N1-N4: Overlapping same-label period fallback, partial-month DISTINCT entity fallback, 3-dim fallback,
--          NaN/Inf granule SIFT_SLA_SKIP fallback, non-exact filter fallback, UNION ALL multi-arm parity
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.enable_agg = on;

CREATE FUNCTION pg_temp.check_10f_ts(tag text, idx regclass, q text, expect text)
RETURNS TABLE(test_name text, ok boolean) LANGUAGE plpgsql AS $$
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
	EXECUTE 'SELECT coalesce(string_agg(x::text, ''|'' ORDER BY x::text), ''<EMPTY>'') FROM (' || q || ') x' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT coalesce(string_agg(x::text, ''|'' ORDER BY x::text), ''<EMPTY>'') FROM (' || q || ') x' INTO b;
	SET LOCAL sift.enable_agg = on;
	plan_ok := CASE
		WHEN NOT f2 THEN true
		WHEN expect = 'map' THEN
			plan LIKE '%Custom Scan (Sift Scope Summary)%Scope Source: Stored summary%'
			AND plan LIKE '%Summary Coverage: Current%'
		WHEN expect = 'stored' THEN
			plan LIKE '%Custom Scan (Sift Two-Level Aggregate)%Scope Source: Stored summary%'
			AND plan LIKE '%Summary Coverage: Current%'
		WHEN expect = 'overlay' THEN
			plan LIKE '%Custom Scan (Sift Two-Level Aggregate)%Scope Source: Stored summary%'
			AND plan LIKE '%Summary Coverage: Corrected with changes%'
		WHEN expect = 'fallback' THEN
			plan NOT LIKE '%Scope Source: Stored summary%'
		WHEN expect = 'two_fallback' THEN
			plan LIKE '%Custom Scan (Sift Two-Level Aggregate)%'
			AND plan NOT LIKE '%Scope Source: Stored summary%'
		WHEN expect = 'parity' THEN true
		ELSE false
	END;
	IF a IS DISTINCT FROM b THEN
		RAISE EXCEPTION '% parity mismatch: ON=% OFF=%', tag, a, b;
	END IF;
	IF NOT plan_ok THEN
		RAISE EXCEPTION '% plan mismatch (expect=%): %', tag, expect, plan;
	END IF;
	test_name := tag;
	ok := true;
	RETURN NEXT;
END $$;

CREATE TABLE gm_ts_10f (
	group_id int NOT NULL,
	entity_id int NOT NULL,
	deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX gm_ts_10f_active ON gm_ts_10f (entity_id, group_id) WHERE deleted_at IS NULL;
CREATE INDEX gm_ts_10f_journal ON gm_ts_10f USING sift_col (entity_id, group_id)
	WITH (track_changes = 'ctid') WHERE deleted_at IS NULL;

INSERT INTO gm_ts_10f VALUES
	(10, 1, NULL), (10, 2, NULL), (10, 3, NULL),
	(20, 3, NULL), (20, 4, NULL),
	(30, 5, NULL),
	(40, 999, NULL);

CREATE TABLE facts_ts_10f (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	src_id int NOT NULL,
	seg text,
	event_date date NOT NULL,
	deleted_at timestamp,
	doc jsonb NOT NULL,
	metrics jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO facts_ts_10f
SELECT
	g,
	1 + ((g - 1) % 5),
	1 + ((g - 1) % 3),
	CASE WHEN g % 37 = 0 THEN NULL WHEN g % 2 = 0 THEN 's0' ELSE 's1' END,
	DATE '2025-01-01' + ((g * 7) % 360),
	CASE WHEN g % 100 = 0 THEN TIMESTAMP '2025-06-01 00:00:00' ELSE NULL END,
	jsonb_build_object(
		'lang', (ARRAY['en', 'es', 'fr'])[1 + (g % 3)],
		'items', CASE
			WHEN g % 120 = 0 THEN '[]'::jsonb
			WHEN g % 41 = 0 THEN jsonb_build_array(
				jsonb_build_object('pol', 'pos', 'score', NULL),
				jsonb_build_object('pol', 'neg', 'score', round((4.0 + (g % 6))::numeric, 1))
			)
			ELSE jsonb_build_array(
				jsonb_build_object('pol', CASE WHEN g % 43 <> 0 THEN (ARRAY['pos', 'neg', 'neu'])[1 + g % 3] END,
				                   'score', round((4.5 + (g % 6))::numeric, 1)),
				jsonb_build_object('pol', CASE WHEN g % 43 <> 0 THEN (ARRAY['pos', 'neg', 'neu'])[1 + (g + 1) % 3] END,
				                   'score', round((5.5 + (g % 5))::numeric, 1))
			)
		END
	),
	jsonb_build_object('overall', 5 + g % 6)
FROM generate_series(1, 12000) g;

VACUUM (FREEZE, ANALYZE) gm_ts_10f, facts_ts_10f;

CREATE INDEX facts_ts_10f_no_bins ON facts_ts_10f USING sift_col
	(entity_id, event_date, src_id, seg, id, deleted_at, doc)
WITH (
	key_order = 'entity_id, event_date',
	paths = 'doc.items[]{pol astext, score float8}',
	track_changes = 'ctid',
	scope = 'group_id: entity_id -> gm_ts_10f(entity_id, group_id) using gm_ts_10f_active max_multiplicity(3)'
);

SELECT $q$
	SELECT count(s.avg_score)
	FROM (
		SELECT f.id, avg(it.score) AS avg_score
		FROM facts_ts_10f f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id
	) s
$q$ AS count_scores \gset
SELECT * FROM pg_temp.check_10f_ts('list_without_buckets', 'facts_ts_10f_no_bins', :'count_scores', 'fallback');
ALTER INDEX facts_ts_10f_no_bins SET (buckets = 'doc.items[].score: [6.0, 8.0]');
SELECT sift.merge('facts_ts_10f_no_bins') AS merged \gset
SELECT * FROM pg_temp.check_10f_ts('list_after_setting_buckets', 'facts_ts_10f_no_bins', :'count_scores', 'stored');
DROP INDEX facts_ts_10f_no_bins;

CREATE INDEX facts_ts_10f_map_list ON facts_ts_10f USING sift_col
	(entity_id, event_date, src_id, seg, id, deleted_at, doc, metrics)
WITH (
	key_order = 'entity_id, event_date',
	paths = 'metrics.* float8, doc.items[]{pol astext, score float8}',
	buckets = 'metrics.*: [6.0, 8.0]; doc.items[].score: [6.0, 8.0]',
	track_changes = 'ctid',
	scope = 'group_id: entity_id -> gm_ts_10f(entity_id, group_id) using gm_ts_10f_active max_multiplicity(3)'
);
SELECT * FROM pg_temp.check_10f_ts('map_with_list_summary', 'facts_ts_10f_map_list', $q$
	SELECT m.k, sum(m.v::float8), count(*)
	FROM facts_ts_10f f
	CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
	WHERE m.k = 'overall' AND f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY m.k
$q$, 'map');
SELECT * FROM pg_temp.check_10f_ts('list_with_map_summary', 'facts_ts_10f_map_list', :'count_scores', 'stored');
DROP INDEX facts_ts_10f_map_list;

-- Intentionally reorder index columns relative to heap table columns to exercise heap_att_leaf mapping.
CREATE INDEX facts_ts_10f_sift ON facts_ts_10f USING sift_col
	(entity_id, event_date, src_id, seg, id, deleted_at, doc)
WITH (
	key_order = 'entity_id, event_date',
	paths = 'doc.lang astext, doc.items[]{pol astext, score float8}',
	buckets = 'src_id: [1, 2]; doc.items[].score: [6.0, 8.0]',
	track_changes = 'ctid',
	scope = 'group_id: entity_id -> gm_ts_10f(entity_id, group_id) using gm_ts_10f_active max_multiplicity(3)'
);

SELECT * FROM pg_temp.check_10f_ts('count_avg_score', 'facts_ts_10f_sift', :'count_scores', 'stored');
SELECT * FROM pg_temp.check_10f_ts('count_min_pol', 'facts_ts_10f_sift', $q$
	SELECT count(s.min_pol)
	FROM (
		SELECT f.id, min(it.pol) AS min_pol
		FROM facts_ts_10f f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id
	) s
$q$, 'fallback');

-- =========================================================================
-- P1: VALUES periods + full aggregate suite + empty spine + month + empty scope
-- =========================================================================
SELECT * FROM pg_temp.check_10f_ts('P1_values_periods_full_aggs', 'facts_ts_10f_sift', $q$
	WITH periods AS (
		SELECT * FROM (VALUES
			('cur',  DATE '2025-07-01', DATE '2025-12-31'),
			('prev', DATE '2025-01-01', DATE '2025-06-30')
		) p(period, start_date, end_date)
	)
	SELECT s.period,
	       round(avg(s.avg_score)::numeric, 6),
	       round(sum(s.avg_score)::numeric, 4),
	       min(s.avg_score),
	       max(s.avg_score),
	       sum(s.item_cnt),
	       round(avg(s.item_cnt)::numeric, 6),
	       sum(s.pos_cnt),
	       sum(s.neg_cnt),
	       count(DISTINCT s.id),
	       count(DISTINCT s.id) FILTER (WHERE s.avg_score >= 8.0),
	       count(DISTINCT s.id) FILTER (WHERE s.avg_score < 6.0),
	       sum(CASE WHEN s.avg_score >= 6.0 AND s.avg_score < 8.0 THEN 1 ELSE 0 END),
	       count(DISTINCT s.entity_id)
	FROM (
		SELECT f.id, f.entity_id, p.period,
		       avg(it.score) AS avg_score,
		       count(*) AS item_cnt,
		       count(*) FILTER (WHERE it.pol = 'pos') AS pos_cnt,
		       count(*) FILTER (WHERE it.pol = 'neg') AS neg_cnt
		FROM facts_ts_10f f
		JOIN periods p ON f.event_date BETWEEN p.start_date AND p.end_date
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL
		  AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id, f.entity_id, p.period
	) s
	GROUP BY s.period
	ORDER BY s.period
$q$, 'stored');

SELECT * FROM pg_temp.check_10f_ts('P1b_left_join_empty_period_spine', 'facts_ts_10f_sift', $q$
	WITH periods AS (
		SELECT * FROM (VALUES
			('cur',   DATE '2025-07-01', DATE '2025-12-31'),
			('empty', DATE '2024-01-01', DATE '2024-01-31')
		) p(period, start_date, end_date)
	),
	all_dates AS (SELECT period FROM periods)
	SELECT ad.period,
	       round(avg(s.avg_score)::numeric, 6),
	       count(DISTINCT s.id),
	       count(DISTINCT s.id) FILTER (WHERE s.avg_score >= 8.0),
	       count(DISTINCT s.entity_id)
	FROM all_dates ad
	LEFT JOIN (
		SELECT f.id, f.entity_id, p.period,
		       avg(it.score) AS avg_score
		FROM facts_ts_10f f
		JOIN periods p ON f.event_date BETWEEN p.start_date AND p.end_date
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL
		  AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id, f.entity_id, p.period
	) s ON s.period = ad.period
	GROUP BY ad.period
	ORDER BY ad.period
$q$, 'stored');

\pset format unaligned
SELECT r.*
FROM (VALUES ('period_values', $v$(VALUES ('cur', DATE '2025-07-01', DATE '2025-12-31'), ('prev', DATE '2025-01-01', DATE '2025-06-30'))$v$),
             ('period_union', $v$(SELECT 'cur', DATE '2025-07-01', DATE '2025-12-31' UNION ALL SELECT 'prev', DATE '2025-01-01', DATE '2025-06-30')$v$),
             ('period_union_same_label', $v$(SELECT 'cur', DATE '2025-07-01', DATE '2025-12-31' UNION ALL SELECT 'cur', DATE '2025-01-01', DATE '2025-06-30')$v$),
             ('period_union_overlap', $v$(SELECT 'cur', DATE '2025-05-01', DATE '2025-12-31' UNION ALL SELECT 'prev', DATE '2025-01-01', DATE '2025-06-30')$v$),
             ('period_values_same_label', $v$(VALUES ('cur', DATE '2025-07-01', DATE '2025-12-31'), ('cur', DATE '2025-01-01', DATE '2025-06-30'))$v$),
             ('period_union_same_label_overlap', $v$(SELECT 'cur', DATE '2025-05-01', DATE '2025-12-31' UNION ALL SELECT 'cur', DATE '2025-01-01', DATE '2025-06-30')$v$)) c(tag, source)
CROSS JOIN (VALUES ('', ''), ('_filtered', 'AND p.period <> ''cur'''), ('_joined', 'AND f.seg <> p.period')) d(suffix, filter)
CROSS JOIN LATERAL pg_temp.check_10f_ts(c.tag || d.suffix, 'facts_ts_10f_sift', format($q$
	SELECT s.period, count(*), sum(s.item_cnt), count(DISTINCT s.id), round(avg(s.avg_score)::numeric, 6)
	FROM (
		SELECT f.id, p.period, avg(it.score) AS avg_score, count(*) AS item_cnt
		FROM facts_ts_10f f
		JOIN %s p(period, start_date, end_date) ON f.event_date BETWEEN p.start_date AND p.end_date
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		  %s
		GROUP BY f.id, p.period
	) s
	GROUP BY s.period
$q$, c.source, d.filter), CASE WHEN d.suffix = '_joined' OR c.tag LIKE '%label_overlap' OR (d.suffix = '_filtered' AND c.tag LIKE '%same_label') THEN 'fallback' ELSE 'stored' END) r;
\pset format aligned

CREATE TABLE t_entities (id int PRIMARY KEY, city text NOT NULL);
INSERT INTO t_entities VALUES (1, 'a'), (2, 'a'), (3, 'b'), (4, 'b'), (5, 'b');
ANALYZE t_entities;

\pset format unaligned
SELECT r.*
FROM (VALUES ('scope_entity_join', '', 'stored'),
             ('scope_entity_filter', 'AND e.city = ''a''', 'fallback')) c(tag, entity_filter, expected)
CROSS JOIN LATERAL pg_temp.check_10f_ts(c.tag, 'facts_ts_10f_sift', format($q$
  WITH periods(period, rng) AS (VALUES
    ('cur', daterange('2025-07-01', '2026-06-30', '[]')),
    ('prev', daterange('2024-07-01', '2025-06-30', '[]'))
  ), all_dates AS (SELECT period FROM periods),
  mapped AS (
    SELECT f.id, f.entity_id, p.period, avg(it.score) AS score,
           count(*) FILTER (WHERE it.pol = 'pos') AS pos,
           count(*) FILTER (WHERE it.pol = 'neg') AS neg,
           count(*) FILTER (WHERE it.pol = 'neu') AS neu, count(*) AS cnt
    FROM facts_ts_10f f
    JOIN periods p ON f.event_date <@ p.rng
    JOIN t_entities e ON e.id = f.entity_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
    WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
      AND e.id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
      %s
    GROUP BY f.id, f.entity_id, p.period
  )
  SELECT a.period, avg(m.score), sum(m.pos), sum(m.neg), sum(m.neu), sum(m.cnt),
         count(DISTINCT m.id), count(DISTINCT m.entity_id),
         count(DISTINCT m.id) FILTER (WHERE m.score >= 8.0),
         count(DISTINCT m.id) FILTER (WHERE m.score <= 6.0),
         count(DISTINCT m.id) FILTER (WHERE m.score > 6.0 AND m.score < 8.0)
  FROM all_dates a LEFT JOIN mapped m USING (period)
  GROUP BY a.period
$q$, c.entity_filter), c.expected) r;
\pset format aligned
DROP TABLE t_entities;

BEGIN;
CREATE TABLE scope_duplicates_10f (entity_id int NOT NULL);
INSERT INTO scope_duplicates_10f SELECT 1 FROM generate_series(1, 5000);
ANALYZE scope_duplicates_10f;
SET LOCAL work_mem = '64kB';
\pset format unaligned
SELECT * FROM pg_temp.check_10f_ts('scope_joined_semi_duplicates', 'facts_ts_10f_sift', $q$
	SELECT count(s.avg_score)
	FROM (
		SELECT f.id, avg(it.score) AS avg_score
		FROM facts_ts_10f f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
		  AND f.entity_id IN (
			SELECT gm.entity_id FROM gm_ts_10f gm
			JOIN scope_duplicates_10f d USING (entity_id)
			WHERE gm.deleted_at IS NULL AND gm.group_id = 10
		  )
		GROUP BY f.id
	) s
$q$, 'two_fallback');
\pset format aligned
ROLLBACK;

SELECT * FROM pg_temp.check_10f_ts('P1c_month_and_unfiltered_excl', 'facts_ts_10f_sift', $q$
	SELECT s.mo,
	       round(avg(s.avg_score)::numeric, 6),
	       sum(s.pos_cnt),
	       count(DISTINCT s.id),
	       count(DISTINCT s.entity_id)
	FROM (
		SELECT f.id, f.entity_id, date_trunc('month', f.event_date)::date AS mo,
		       avg(it.score) AS avg_score,
		       count(*) FILTER (WHERE it.pol = 'pos') AS pos_cnt
		FROM facts_ts_10f f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id, f.entity_id, date_trunc('month', f.event_date)::date
	) s
	GROUP BY s.mo
	ORDER BY s.mo
$q$, 'stored');

SELECT * FROM pg_temp.check_10f_ts('P1d_zero_match_empty_scope', 'facts_ts_10f_sift', $q$
	SELECT count(DISTINCT s.id), round(avg(s.avg_score)::numeric, 6)
	FROM (
		SELECT f.id, avg(it.score) AS avg_score
		FROM facts_ts_10f f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL
		  AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 40)
		GROUP BY f.id
	) s
$q$, 'stored');

-- =========================================================================
-- P2: 1D/2D scope dims & rollups, JSON dim, GROUPING SETS, overlapping periods
-- =========================================================================
SELECT * FROM pg_temp.check_10f_ts('P2a_dim_rollup_and_filter', 'facts_ts_10f_sift', $q$
	WITH periods AS (
		SELECT * FROM (VALUES
			('cur',  DATE '2025-07-01', DATE '2025-12-31'),
			('prev', DATE '2025-01-01', DATE '2025-06-30')
		) p(period, start_date, end_date)
	)
	SELECT s.period, s.src_id,
	       round(avg(s.avg_score)::numeric, 6),
	       min(s.avg_score),
	       max(s.avg_score),
	       sum(s.pos_cnt),
	       count(DISTINCT s.id) FILTER (WHERE s.avg_score >= 8.0),
	       count(DISTINCT s.entity_id)
	FROM (
		SELECT f.id, f.entity_id, p.period, f.src_id,
		       avg(it.score) AS avg_score,
		       count(*) FILTER (WHERE it.pol = 'pos') AS pos_cnt
		FROM facts_ts_10f f
		JOIN periods p ON f.event_date BETWEEN p.start_date AND p.end_date
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL
		  AND f.seg = 's0'
		  AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id, f.entity_id, p.period, f.src_id
	) s
	GROUP BY s.period, s.src_id
	ORDER BY s.period, s.src_id
$q$, 'stored');

SELECT * FROM pg_temp.check_10f_ts('P2b_json_dim_and_seg_null_parity', 'facts_ts_10f_sift', $q$
	SELECT s.lang,
	       round(avg(s.avg_score)::numeric, 6),
	       count(DISTINCT s.id),
	       count(DISTINCT s.entity_id)
	FROM (
		SELECT f.id, f.entity_id, f.doc ->> 'lang' AS lang,
		       avg(it.score) AS avg_score
		FROM facts_ts_10f f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL
		  AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id, f.entity_id, f.doc ->> 'lang'
	) s
	GROUP BY s.lang
	ORDER BY s.lang
$q$, 'stored');

SELECT * FROM pg_temp.check_10f_ts('P2b2_uncovered_rollup_parity', 'facts_ts_10f_sift', $q$
	SELECT s.lang, s.seg,
	       round(avg(s.avg_score)::numeric, 6),
	       count(DISTINCT s.id),
	       count(DISTINCT s.entity_id)
	FROM (
		SELECT f.id, f.entity_id, f.doc ->> 'lang' AS lang, f.seg,
		       avg(it.score) AS avg_score
		FROM facts_ts_10f f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL
		  AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id, f.entity_id, f.doc ->> 'lang', f.seg
	) s
	GROUP BY s.lang, s.seg
	ORDER BY s.lang, s.seg NULLS FIRST
$q$, 'parity');

SELECT * FROM pg_temp.check_10f_ts('P2c_grouping_sets_const_key', 'facts_ts_10f_sift', $q$
	WITH periods AS (
		SELECT * FROM (VALUES
			('cur',  DATE '2025-07-01', DATE '2025-12-31'),
			('prev', DATE '2025-01-01', DATE '2025-06-30')
		) p(period, start_date, end_date)
	)
	SELECT s.period, s.src_id, s.tag,
	       GROUPING(s.period, s.src_id) AS gmask,
	       round(avg(s.avg_score)::numeric, 6),
	       sum(s.pos_cnt),
	       count(DISTINCT s.entity_id)
	FROM (
		SELECT f.id, f.entity_id, p.period, f.src_id, 'all'::text AS tag,
		       avg(it.score) AS avg_score,
		       count(*) FILTER (WHERE it.pol = 'pos') AS pos_cnt
		FROM facts_ts_10f f
		JOIN periods p ON f.event_date BETWEEN p.start_date AND p.end_date
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL
		  AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id, f.entity_id, p.period, f.src_id
	) s
	GROUP BY GROUPING SETS ((s.period, s.src_id, s.tag), (s.period, s.tag), (s.tag))
	ORDER BY gmask, s.period NULLS FIRST, s.src_id NULLS FIRST
$q$, 'stored');

SELECT * FROM pg_temp.check_10f_ts('P2d_overlapping_disjoint_labels', 'facts_ts_10f_sift', $q$
	WITH periods AS (
		SELECT * FROM (VALUES
			('h1', DATE '2025-01-01', DATE '2025-06-30'),
			('mid', DATE '2025-04-01', DATE '2025-09-30')
		) p(period, start_date, end_date)
	)
	SELECT s.period, round(avg(s.avg_score)::numeric, 6), count(DISTINCT s.id), count(DISTINCT s.entity_id)
	FROM (
		SELECT f.id, f.entity_id, p.period, avg(it.score) AS avg_score
		FROM facts_ts_10f f
		JOIN periods p ON f.event_date BETWEEN p.start_date AND p.end_date
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL
		  AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id, f.entity_id, p.period
	) s
	GROUP BY s.period
	ORDER BY s.period
$q$, 'stored');

-- =========================================================================
-- P3: Live overlay (L0 INSERT w/ JNULL, DELETE DV, pair edit) & L0 flush + VACUUM
-- =========================================================================
INSERT INTO facts_ts_10f VALUES
	(12001, 2, 1, 's0', DATE '2025-08-10', NULL,
	 '{"lang":"en","items":[{"pol":"pos","score":9.5},{"pol":"neg","score":null}]}'::jsonb),
	(12002, 4, 2, 's1', DATE '2025-08-11', NULL,
	 '{"lang":"es","items":[{"pol":"pos","score":8.5}]}'::jsonb);
DELETE FROM facts_ts_10f WHERE id = 1;
INSERT INTO gm_ts_10f VALUES (10, 4, NULL);

SELECT * FROM pg_temp.check_10f_ts('P3_overlay_additive_and_bins', 'facts_ts_10f_sift', $q$
	WITH periods AS (
		SELECT * FROM (VALUES
			('cur', DATE '2025-07-01', DATE '2025-12-31'),
			('prev', DATE '2025-01-01', DATE '2025-06-30')
		) p(period, start_date, end_date)
	)
	SELECT s.period,
	       round(avg(s.avg_score)::numeric, 6),
	       sum(s.pos_cnt),
	       count(DISTINCT s.id),
	       count(DISTINCT s.id) FILTER (WHERE s.avg_score >= 8.0)
	FROM (
		SELECT f.id, p.period, avg(it.score) AS avg_score,
		       count(*) FILTER (WHERE it.pol = 'pos') AS pos_cnt
		FROM facts_ts_10f f
		JOIN periods p ON f.event_date BETWEEN p.start_date AND p.end_date
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL
		  AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id, p.period
	) s
	GROUP BY s.period
	ORDER BY s.period
$q$, 'overlay');

SELECT * FROM pg_temp.check_10f_ts('P3b_overlay_dim_groupby', 'facts_ts_10f_sift', $q$
	SELECT s.src_id, round(avg(s.avg_score)::numeric, 6), count(DISTINCT s.id), sum(s.item_cnt)
	FROM (
		SELECT f.id, f.src_id, avg(it.score) AS avg_score, count(*) AS item_cnt
		FROM facts_ts_10f f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL
		  AND f.seg = 's0'
		  AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id, f.src_id
	) s
	GROUP BY s.src_id
	ORDER BY s.src_id
$q$, 'overlay');

SELECT * FROM pg_temp.check_10f_ts('P3c_overlay_pair_edit_dist_ent_fallback', 'facts_ts_10f_sift', $q$
	SELECT s.src_id, round(avg(s.avg_score)::numeric, 6), count(DISTINCT s.entity_id)
	FROM (
		SELECT f.id, f.entity_id, f.src_id, avg(it.score) AS avg_score
		FROM facts_ts_10f f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL
		  AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id, f.entity_id, f.src_id
	) s
	GROUP BY s.src_id
	ORDER BY s.src_id
$q$, 'fallback');

INSERT INTO facts_ts_10f
SELECT 20000 + g, 2, 1, 's0', DATE '2025-09-01' + (g % 20), NULL,
       '{"lang":"en","items":[{"pol":"pos","score":9.0}]}'::jsonb
FROM generate_series(1, 300) g;
VACUUM (ANALYZE) facts_ts_10f;

SELECT * FROM pg_temp.check_10f_ts('P3d_after_l0_flush_vacuum', 'facts_ts_10f_sift', $q$
	SELECT s.src_id, round(avg(s.avg_score)::numeric, 6), count(DISTINCT s.id), sum(s.pos_cnt)
	FROM (
		SELECT f.id, f.src_id, avg(it.score) AS avg_score,
		       count(*) FILTER (WHERE it.pol = 'pos') AS pos_cnt
		FROM facts_ts_10f f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL
		  AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id, f.src_id
	) s
	GROUP BY s.src_id
	ORDER BY s.src_id
$q$, 'overlay');

-- =========================================================================
-- N1-N4: Negative / adversarial fallbacks + exact PG parity
-- =========================================================================
SELECT * FROM pg_temp.check_10f_ts('N1_overlapping_same_label_fallback', 'facts_ts_10f_sift', $q$
	WITH periods AS (
		SELECT * FROM (VALUES
			('same', DATE '2025-01-01', DATE '2025-06-30'),
			('same', DATE '2025-04-01', DATE '2025-09-30')
		) p(period, start_date, end_date)
	)
	SELECT s.period, round(avg(s.avg_score)::numeric, 6), count(DISTINCT s.id)
	FROM (
		SELECT f.id, p.period, avg(it.score) AS avg_score
		FROM facts_ts_10f f
		JOIN periods p ON f.event_date BETWEEN p.start_date AND p.end_date
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL
		  AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id, p.period
	) s
	GROUP BY s.period
$q$, 'fallback');

SELECT * FROM pg_temp.check_10f_ts('overlapping_same_label_without_distinct', 'facts_ts_10f_sift', $q$
	SELECT s.period, count(*), sum(s.item_cnt)
	FROM (
		SELECT f.id, p.period, count(*) AS item_cnt
		FROM facts_ts_10f f
		JOIN (VALUES
			('same', DATE '2025-01-01', DATE '2025-06-30'),
			('same', DATE '2025-04-01', DATE '2025-09-30')
		) p(period, start_date, end_date) ON f.event_date BETWEEN p.start_date AND p.end_date
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id, p.period
	) s
	GROUP BY s.period
$q$, 'fallback');

SELECT * FROM pg_temp.check_10f_ts('overlapping_distinct_labels_without_grouping', 'facts_ts_10f_sift', $q$
	SELECT count(*), sum(s.item_cnt)
	FROM (
		SELECT f.id, count(*) AS item_cnt
		FROM facts_ts_10f f
		JOIN (VALUES
			('first', DATE '2025-01-01', DATE '2025-06-30'),
			('second', DATE '2025-04-01', DATE '2025-09-30')
		) p(period, start_date, end_date) ON f.event_date BETWEEN p.start_date AND p.end_date
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id
	) s
$q$, 'fallback');

SELECT * FROM pg_temp.check_10f_ts('N2_partial_month_dayblocks_dset_filter', 'facts_ts_10f_sift', $q$
	SELECT s.mo, round(avg(s.avg_score)::numeric, 6), count(DISTINCT s.entity_id)
	FROM (
		SELECT f.id, f.entity_id, date_trunc('month', f.event_date)::date AS mo,
		       avg(it.score) AS avg_score
		FROM facts_ts_10f f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL
		  AND f.event_date >= DATE '2025-01-15' AND f.event_date <= DATE '2025-03-31'
		  AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id, f.entity_id, date_trunc('month', f.event_date)::date
	) s
	GROUP BY s.mo
	ORDER BY s.mo
$q$, 'overlay');

SELECT * FROM pg_temp.check_10f_ts('N3_three_dims_fallback', 'facts_ts_10f_sift', $q$
	SELECT s.src_id, s.seg, s.lang, round(avg(s.avg_score)::numeric, 6), count(DISTINCT s.id)
	FROM (
		SELECT f.id, f.src_id, f.seg, f.doc ->> 'lang' AS lang, avg(it.score) AS avg_score
		FROM facts_ts_10f f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL
		  AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id, f.src_id, f.seg, f.doc ->> 'lang'
	) s
	GROUP BY s.src_id, s.seg, s.lang
	ORDER BY s.src_id, s.seg NULLS FIRST, s.lang
$q$, 'fallback');

INSERT INTO facts_ts_10f VALUES
	(30001, 5, 1, 's0', DATE '2025-08-15', NULL,
	 '{"lang":"en","items":[{"pol":"pos","score":"NaN"}]}'::jsonb);

SELECT * FROM pg_temp.check_10f_ts('N4_nan_aside_fallback_group30', 'facts_ts_10f_sift', $q$
	SELECT s.src_id, avg(s.avg_score), count(DISTINCT s.id), sum(s.pos_cnt)
	FROM (
		SELECT f.id, f.src_id, avg(it.score) AS avg_score,
		       count(*) FILTER (WHERE it.pol = 'pos') AS pos_cnt
		FROM facts_ts_10f f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL
		  AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 30)
		GROUP BY f.id, f.src_id
	) s
	GROUP BY s.src_id
	ORDER BY s.src_id
$q$, 'fallback');

SELECT * FROM pg_temp.check_10f_ts('N5_union_all_disjoint_arms_parity', 'facts_ts_10f_sift', $q$
	SELECT s.arm, round(avg(s.avg_score)::numeric, 6), count(DISTINCT s.id)
	FROM (
		SELECT f.id, 'a1'::text AS arm, avg(it.score) AS avg_score
		FROM facts_ts_10f f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL
		  AND f.src_id = 1
		  AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id
		UNION ALL
		SELECT f.id, 'a2'::text AS arm, avg(it.score) AS avg_score
		FROM facts_ts_10f f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL
		  AND f.src_id = 2
		  AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id
	) s
	GROUP BY s.arm
	ORDER BY s.arm
$q$, 'parity');

-- Non-UTC timezone must fall back for date_trunc('month', event_date) -> PG parity
SET LOCAL TimeZone = 'America/New_York';
SELECT * FROM pg_temp.check_10f_ts('N6_non_utc_month_fallback', 'facts_ts_10f_sift', $q$
	SELECT s.mo, round(avg(s.avg_score)::numeric, 6), count(DISTINCT s.id)
	FROM (
		SELECT f.id, date_trunc('month', f.event_date)::date AS mo, avg(it.score) AS avg_score
		FROM facts_ts_10f f
		CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') AS it(pol text, score float8)
		WHERE f.deleted_at IS NULL
		  AND it.score IS NOT NULL
		  AND f.entity_id IN (SELECT entity_id FROM gm_ts_10f WHERE deleted_at IS NULL AND group_id = 10)
		GROUP BY f.id, date_trunc('month', f.event_date)::date
	) s
	GROUP BY s.mo
	ORDER BY s.mo
$q$, 'fallback');
RESET TimeZone;

DROP TABLE facts_ts_10f, gm_ts_10f;
