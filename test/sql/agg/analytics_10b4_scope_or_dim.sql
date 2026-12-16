-- Track 10B / Worker 4: O(1) Sift Scope Summary surgical gates:
--   P5a: periods VALUES <@ + redundant OR-of-ANDs date WHERE (sound implication only)
--   P5b: periods VALUES <@ + COUNT(DISTINCT member_col) via SiftScopeDSet
--   P5c: periods VALUES <@ + SiftScopeDimPlan dim filters (IN, !=, IS NULL, DICT, GROUP BY)
--   Negative cases: partial overlap, boundary mismatch, NULL/empty/infinite ranges,
--   mixed non-date predicate in OR arm, and COUNT(DISTINCT member_col) + dim filter.
\set ON_ERROR_STOP on
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE TABLE entity_clusters (
	id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
	entity_id bigint NOT NULL,
	cluster_id bigint NOT NULL,
	deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX entity_clusters_active_pairs
	ON entity_clusters (entity_id, cluster_id)
	WHERE deleted_at IS NULL;
CREATE INDEX entity_clusters_journal
	ON entity_clusters USING sift_col (entity_id, cluster_id)
	WITH (track_changes = 'ctid') WHERE deleted_at IS NULL;

INSERT INTO entity_clusters (entity_id, cluster_id, deleted_at)
SELECT e, 1, NULL::timestamptz FROM unnest(ARRAY[1, 2]) e
UNION ALL
SELECT g, 1, NULL::timestamptz FROM generate_series(101, 120) g
UNION ALL
SELECT g, 2, NULL::timestamptz FROM generate_series(201, 220) g
UNION ALL
SELECT 99, 1, TIMESTAMPTZ '2025-01-01 00:00:00Z';

CREATE TABLE facts (
	id bigint PRIMARY KEY,
	entity_id bigint NOT NULL,
	tenant_id bigint,
	src_id int NOT NULL,
	region_code text,
	event_date date NOT NULL,
	deleted_at timestamptz,
	doc jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT
	g,
	CASE
		WHEN g <= 1024 THEN 1
		WHEN g <= 2048 THEN 2
		WHEN g <= 2560 THEN 101 + ((g - 2049) % 20)
		ELSE 201 + ((g - 2561) % 20)
	END,
	CASE WHEN g % 19 = 0 THEN NULL ELSE 10 + (g % 4) END,
	1 + (g % 4),
	CASE WHEN g % 29 = 0 THEN NULL ELSE (ARRAY['US', 'GB', 'DE', 'BR'])[1 + (g % 4)] END,
	CASE
		WHEN g <= 1024 THEN DATE '2025-01-01' + ((g - 1) % 365)
		WHEN g <= 2048 THEN DATE '2024-01-01' + ((g - 1025) % 366)
		ELSE DATE '2024-01-01' + ((g - 2049) % 731)
	END,
	CASE WHEN g % 256 = 0 THEN TIMESTAMPTZ '2025-06-15 00:00:00Z' ELSE NULL END,
	CASE WHEN g % 101 = 0 THEN NULL ELSE
		format('{"overall":%s,"overall_sub":%s}',
			round((4.0 + (g % 61) * 0.1)::numeric, 1),
			round((3.5 + ((g * 3) % 65) * 0.1)::numeric, 1))::jsonb
	END
FROM generate_series(1, 3072) g;

INSERT INTO facts VALUES
	(4001, 1, NULL, 1, 'US', DATE '2025-06-30', NULL, '{"overall":9.2}'::jsonb),
	(4002, 1, 10,   2, 'GB', DATE '2025-07-01', NULL, '{"overall":8.4}'::jsonb),
	(4003, 2, 11,   3, NULL, DATE '2024-06-30', NULL, '{"overall":5.1}'::jsonb),
	(4004, 2, NULL, 1, 'DE', DATE '2024-07-01', NULL, '{"overall":7.7}'::jsonb);

CREATE TABLE ts_facts (
	id bigint PRIMARY KEY,
	entity_id bigint NOT NULL,
	src_id int NOT NULL,
	event_ts timestamptz NOT NULL,
	deleted_at timestamptz,
	doc jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO ts_facts
SELECT
	g,
	1 + (g % 2),
	1 + (g % 4),
	TIMESTAMPTZ '2024-01-01 00:00:00Z' + ((g % 730) || ' days')::interval + ((g % 24) || ' hours')::interval,
	CASE WHEN g % 180 = 0 THEN TIMESTAMPTZ '2025-06-01 00:00:00Z' ELSE NULL END,
	format('{"overall":%s}', round((4.0 + (g % 61) * 0.1)::numeric, 1))::jsonb
FROM generate_series(1, 1024) g;

VACUUM (FREEZE, ANALYZE) entity_clusters, facts, ts_facts;

CREATE INDEX facts_10b4_col ON facts USING sift_col (
	id, entity_id, tenant_id, src_id, region_code, event_date, deleted_at, doc
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'doc.* float8',
	buckets = 'doc.*: [6.0, 8.0]',
	track_changes = 'ctid',
	scope = 'cluster_id: entity_id -> entity_clusters(entity_id, cluster_id) using entity_clusters_active_pairs max_multiplicity(3)'
);

CREATE INDEX ts_facts_10b4_col ON ts_facts USING sift_col (
	id, entity_id, src_id, event_ts, deleted_at, doc
) WITH (
	key_order = 'entity_id, event_ts',
	paths = 'doc.* float8',
	buckets = 'doc.*: [6.0, 8.0]',
	track_changes = 'ctid',
	scope = 'cluster_id: entity_id -> entity_clusters(entity_id, cluster_id) using entity_clusters_active_pairs max_multiplicity(3)'
);

CREATE FUNCTION pg_temp.check_scope(
	label text,
	q text,
	want_summary boolean DEFAULT true
) RETURNS TABLE(test_name text, parity_ok boolean, got_summary boolean) LANGUAGE plpgsql AS $$
DECLARE
	pj jsonb;
	sift_rows jsonb;
	pg_rows jsonb;
	is_summary boolean;
BEGIN
	PERFORM set_config('sift.enable_scan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.enable_col_scan', 'on', true);

	EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, FORMAT JSON) ' || q INTO pj;
	is_summary := jsonb_path_exists(pj, '$.**."Scope Source" ? (@ == "Stored summary")')
		AND NOT jsonb_path_exists(pj, '$.**."Granules" ? (@ like_regex "^[1-9][0-9]* scanned")');

	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (' || q || ') t' INTO sift_rows;

	PERFORM set_config('sift.enable_scan', 'off', true);
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('sift.enable_col_scan', 'off', true);
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), ''[]''::jsonb) FROM (' || q || ') t' INTO pg_rows;

	PERFORM set_config('sift.enable_scan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.enable_col_scan', 'on', true);

	IF sift_rows IS DISTINCT FROM pg_rows THEN
		RAISE EXCEPTION '%: PG-vs-Sift parity mismatch! sift=% pg=%', label, sift_rows, pg_rows;
	END IF;
	IF want_summary AND NOT is_summary THEN
		RAISE EXCEPTION '%: expected Stored summary, got plan=%', label, pj;
	END IF;
	IF NOT want_summary AND is_summary THEN
		RAISE EXCEPTION '%: expected Stored summary rejection, got plan=%', label, pj;
	END IF;
	RETURN QUERY SELECT label, true, is_summary;
END $$;

CREATE TABLE t10b4_cases (ord int, label text, want_summary boolean, q text);
INSERT INTO t10b4_cases VALUES
	(1, 'P5_ctrl_scope_periods', true, $$
		SELECT p.period, count(DISTINCT f.id) AS n_rows,
		       round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v,
		       count(*) FILTER (WHERE (f.doc->>'overall')::float8 >= 8.0) AS n_hi
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
		             (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		GROUP BY p.period
	$$),
	(2, 'P5a_scope_periods_or', true, $$
		SELECT p.period, count(DISTINCT f.id) AS n_rows,
		       round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
		             (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND ((f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01')
		       OR (f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-07-01'))
		GROUP BY p.period
	$$),
	(3, 'P5a_or_closed_and_wider', true, $$
		SELECT p.period, count(DISTINCT f.id) AS n_rows,
		       round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-06-30', '[]')),
		             (2, daterange('2024-01-01', '2024-07-01', '[]'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND ((f.event_date >= DATE '2025-01-01' AND f.event_date <= DATE '2025-06-30')
		       OR (f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-07-02'))
		GROUP BY p.period
	$$),
	(4, 'P5a_or_per_month', true, $$
		SELECT p.period, date_trunc('month', f.event_date) AS mo,
		       count(DISTINCT f.id) AS n_rows,
		       round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
		             (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND ((f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01')
		       OR (f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-07-01'))
		GROUP BY p.period, 2
	$$),
	(5, 'P5a_or_tstzrange', true, $$
		SELECT p.period, count(DISTINCT f.id) AS n_rows,
		       round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v
		FROM ts_facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, tstzrange('2025-01-01 00:00:00Z', '2025-07-01 00:00:00Z', '[)')),
		             (2, tstzrange('2024-01-01 00:00:00Z', '2024-07-01 00:00:00Z', '[)'))) AS p(period, range)
		  ON f.event_ts <@ p.range
		WHERE f.deleted_at IS NULL
		  AND ((f.event_ts >= TIMESTAMPTZ '2025-01-01 00:00:00Z' AND f.event_ts < TIMESTAMPTZ '2025-07-01 00:00:00Z')
		       OR (f.event_ts >= TIMESTAMPTZ '2024-01-01 00:00:00Z' AND f.event_ts < TIMESTAMPTZ '2024-07-01 00:00:00Z'))
		GROUP BY p.period
	$$),
	(6, 'P5b_scope_dist_entity', true, $$
		SELECT p.period, count(DISTINCT f.id) AS n_rows, count(DISTINCT f.entity_id) AS n_ent,
		       round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
		             (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		GROUP BY p.period
	$$),
	(7, 'P5b_dist_entity_or_month', true, $$
		SELECT p.period, date_trunc('month', f.event_date) AS mo,
		       count(DISTINCT f.id) AS n_rows, count(DISTINCT f.entity_id) AS n_ent
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
		             (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND ((f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01')
		       OR (f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-07-01'))
		GROUP BY p.period, 2
	$$),
	(8, 'P5c_scope_periods_dim_filter', true, $$
		SELECT p.period, count(DISTINCT f.id) AS n_rows,
		       round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
		             (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND f.src_id IN (1, 2)
		GROUP BY p.period
	$$),
	(9, 'P5c_dim_ne_with_nulls', true, $$
		SELECT p.period, count(DISTINCT f.id) AS n_rows,
		       round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
		             (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND f.tenant_id != 10
		GROUP BY p.period
	$$),
	(10, 'P5c_dim_is_null', true, $$
		SELECT p.period, count(DISTINCT f.id) AS n_rows,
		       round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
		             (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND f.tenant_id IS NULL
		GROUP BY p.period
	$$),
	(11, 'P5c_dim_in_nullable', true, $$
		SELECT p.period, count(DISTINCT f.id) AS n_rows,
		       round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
		             (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND f.tenant_id IN (10, 12)
		GROUP BY p.period
	$$),
	(12, 'P5c_dim_dict_in_and_ne_month', true, $$
		SELECT p.period, date_trunc('month', f.event_date) AS mo,
		       count(DISTINCT f.id) AS n_rows,
		       round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
		             (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND f.region_code IN ('US', 'GB')
		  AND f.src_id != 4
		GROUP BY p.period, 2
	$$),
	(13, 'P5c_dim_group_by_and_empty_period', true, $$
		SELECT p.period, f.src_id, count(DISTINCT f.id) AS n_rows,
		       round(sum((f.doc->>'overall')::float8)::numeric, 6) AS sum_v
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
		             (2, daterange('2030-01-01', '2030-02-01', '[)'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND f.src_id IN (1, 2, 3)
		GROUP BY p.period, f.src_id
	$$),
	(14, 'P5ac_or_plus_dim_filter_month', true, $$
		SELECT p.period, date_trunc('month', f.event_date) AS mo,
		       count(DISTINCT f.id) AS n_rows,
		       round(avg((f.doc->>'overall')::float8)::numeric, 6) AS avg_v
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
		             (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND f.src_id IN (1, 2)
		  AND ((f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01')
		       OR (f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-07-01'))
		GROUP BY p.period, 2
	$$),
	-- Negative / adversarial soundness checks (must reject Stored summary, exact parity)
	(15, 'N1_or_partial_overlap', false, $$
		SELECT p.period, count(DISTINCT f.id) AS n_rows
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
		             (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND ((f.event_date >= DATE '2025-02-01' AND f.event_date < DATE '2025-07-01')
		       OR (f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-07-01'))
		GROUP BY p.period
	$$),
	(16, 'N2_or_boundary_mismatch', false, $$
		SELECT p.period, count(DISTINCT f.id) AS n_rows
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-06-30', '[]')),
		             (2, daterange('2024-01-01', '2024-06-30', '[]'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND ((f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-06-30')
		       OR (f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-07-01'))
		GROUP BY p.period
	$$),
	(17, 'N3_or_null_range', false, $$
		SELECT p.period, count(DISTINCT f.id) AS n_rows
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
		             (2, NULL::daterange)) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND ((f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01')
		       OR (f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-07-01'))
		GROUP BY p.period
	$$),
	(18, 'N4_or_empty_range', false, $$
		SELECT p.period, count(DISTINCT f.id) AS n_rows
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
		             (2, 'empty'::daterange)) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND ((f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01')
		       OR (f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-07-01'))
		GROUP BY p.period
	$$),
	(19, 'N5_or_infinite_bounds', false, $$
		SELECT p.period, count(DISTINCT f.id) AS n_rows
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange(NULL, '2025-07-01', '[)'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND ((f.event_date < DATE '2025-07-01')
		       OR (f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-07-01'))
		GROUP BY p.period
	$$),
	(20, 'N6_or_extra_nondate_pred', false, $$
		SELECT p.period, count(DISTINCT f.id) AS n_rows
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
		             (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND ((f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01' AND f.src_id = 1)
		       OR (f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-07-01'))
		GROUP BY p.period
	$$),
	(21, 'N7_or_uncovered_second_period', false, $$
		SELECT p.period, count(DISTINCT f.id) AS n_rows
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
		             (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND ((f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01')
		       OR (f.event_date >= DATE '2023-01-01' AND f.event_date < DATE '2023-07-01'))
		GROUP BY p.period
	$$),
	(22, 'N8_periods_dim_plus_dist_entity', false, $$
		SELECT p.period, count(DISTINCT f.id) AS n_rows, count(DISTINCT f.entity_id) AS n_ent
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
		             (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND f.src_id IN (1, 2)
		GROUP BY p.period
	$$),
	(23, 'N9_or_contradictory_arm', false, $$
		SELECT p.period, count(DISTINCT f.id) AS n_rows
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND ((f.event_date >= DATE '2025-07-01' AND f.event_date < DATE '2025-01-01')
		       OR (f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-07-01'))
		GROUP BY p.period
	$$),
	(24, 'N10_or_tstz_boundary_mismatch', false, $$
		SELECT p.period, count(DISTINCT f.id) AS n_rows
		FROM ts_facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, tstzrange('2025-01-01 00:00:00Z', '2025-07-01 00:00:00Z', '[]')),
		             (2, tstzrange('2024-01-01 00:00:00Z', '2024-07-01 00:00:00Z', '[)'))) AS p(period, range)
		  ON f.event_ts <@ p.range
		WHERE f.deleted_at IS NULL
		  AND ((f.event_ts >= TIMESTAMPTZ '2025-01-01 00:00:00Z' AND f.event_ts < TIMESTAMPTZ '2025-07-01 00:00:00Z')
		       OR (f.event_ts >= TIMESTAMPTZ '2024-01-01 00:00:00Z' AND f.event_ts < TIMESTAMPTZ '2024-07-01 00:00:00Z'))
		GROUP BY p.period
	$$),
	(25, 'N11_or_two_or_clauses', false, $$
		SELECT p.period, count(DISTINCT f.id) AS n_rows
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
		             (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND ((f.event_date >= DATE '2025-01-01' AND f.event_date < DATE '2025-07-01')
		       OR (f.event_date >= DATE '2024-01-01' AND f.event_date < DATE '2024-07-01'))
		  AND (f.src_id = 1 OR f.region_code = 'US')
		GROUP BY p.period
	$$),
	(26, 'P5c_dim_not_all_null_array', true, $$
		SELECT p.period, count(DISTINCT f.id) AS n_rows
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
		             (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND f.tenant_id <> ALL(ARRAY[10, NULL]::bigint[])
		GROUP BY p.period
	$$),
	(27, 'P5c_dim_agg_filter_clause', true, $$
		SELECT p.period, count(DISTINCT f.id) AS n_rows,
		       count(*) FILTER (WHERE f.region_code = 'US') AS n_us
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.cluster_id = 1 AND ec.deleted_at IS NULL
		JOIN (VALUES (1, daterange('2025-01-01', '2025-07-01', '[)')),
		             (2, daterange('2024-01-01', '2024-07-01', '[)'))) AS p(period, range)
		  ON f.event_date <@ p.range
		WHERE f.deleted_at IS NULL
		  AND f.src_id IN (1, 2)
		GROUP BY p.period
	$$);

SELECT test_name, parity_ok, got_summary
FROM t10b4_cases, LATERAL pg_temp.check_scope(label, q, want_summary)
ORDER BY ord;

-- Live L0 overlay + pair edits parity
INSERT INTO facts VALUES
	(5001, 1, NULL, 1, 'US', DATE '2025-06-30', NULL, '{"overall":9.5}'::jsonb),
	(5002, 2, 10,   2, 'GB', DATE '2024-03-15', NULL, '{"overall":4.5}'::jsonb),
	(5003, 105, 11, 2, NULL, DATE '2025-04-10', NULL, '{"overall":8.8}'::jsonb);
UPDATE facts SET deleted_at = TIMESTAMPTZ '2025-07-01 00:00:00Z' WHERE id = 4001;
DELETE FROM facts WHERE id = 4003;
INSERT INTO entity_clusters (entity_id, cluster_id) VALUES (301, 1);
INSERT INTO facts VALUES (5004, 301, 12, 1, 'US', DATE '2025-05-01', NULL, '{"overall":9.0}'::jsonb);

SELECT test_name || '_live' AS test_name, parity_ok, got_summary
FROM t10b4_cases, LATERAL pg_temp.check_scope(label, q, want_summary)
WHERE ord IN (2, 6, 8, 9, 10, 14, 16, 22)
ORDER BY ord;

DROP TABLE t10b4_cases, ts_facts, facts, entity_clusters;
RESET TimeZone;
