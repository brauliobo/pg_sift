-- Track 10C-3: Sift Scope Summary
--   10C-3A: Filtered COUNT(DISTINCT entity_id) FILTER (WHERE (doc->>'overall')::float8 IS NOT NULL)
--           Tier 1 native dset[1] + Tier 2 SEC_SCOPE_ENTITY_MONTH fallback + null-measure entity trap
--   10C-3B: Shifted month group key (date_trunc('month', event_date)::date + INTERVAL '1 year')::date (+ overflow fallback)
--   10C-3C: perset=entity via SEC_SCOPE_ENTITY_MONTH (GROUP BY f.entity_id[, month])
--   Covers C0c, T3a, T3b, T3c, T3d, T3e, live L0/DV/pair-edit overlays, F2 Stored summary hits, and F1 parity.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.test_create_format1 = off;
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

CREATE TABLE acct_links (
	id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
	acct_id bigint NOT NULL,
	entity_id bigint,
	cluster_id bigint,
	deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX acct_links_ent_pairs
	ON acct_links (entity_id, acct_id)
	WHERE deleted_at IS NULL AND entity_id IS NOT NULL;
CREATE UNIQUE INDEX acct_links_cluster_pairs
	ON acct_links (cluster_id, acct_id)
	WHERE deleted_at IS NULL AND cluster_id IS NOT NULL;

-- Cluster 1: entities 1..10 (+ soft-deleted-only entity 21); Cluster 2: entities 8..16 (entities 8..10 overlap -> multiplicity 2)
INSERT INTO entity_clusters (entity_id, cluster_id)
SELECT e, 1 FROM generate_series(1, 10) e
UNION ALL
SELECT 21, 1
UNION ALL
SELECT e, 2 FROM generate_series(8, 16) e;

-- Acct 45: direct entity 17 UNION cluster 1 (entities 1..10)
INSERT INTO acct_links (acct_id, entity_id, cluster_id) VALUES (45, 17, NULL), (45, NULL, 1);

CREATE TABLE facts (
	id bigint PRIMARY KEY,
	entity_id bigint,
	src_id int NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamptz,
	doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

-- Built-in traps:
--  1) g % 100 = 0 -> soft-deleted (deleted_at IS NOT NULL)
--  2) Entity 10 in 2025-07 has ONLY rows omitting 'overall' (dist_all=10 vs dist_nn=9)
--  3) 'overall' is primary bucketed map measure (dset[1], Tier 1); 'metric1' has more nulls so
--     entity 9 in 2025-08 omitting 'metric1' tests Tier 2 SEC_SCOPE_ENTITY_MONTH fallback.
INSERT INTO facts
SELECT
	g,
	1 + ((g - 1) % 20) AS entity_id,
	1 + (g % 5) AS src_id,
	DATE '2024-07-01' + ((g * 7) % 730) AS event_date,
	CASE WHEN g % 100 = 0 THEN TIMESTAMPTZ '2026-01-15 00:00:00Z' ELSE NULL END AS deleted_at,
	CASE
		WHEN ((1 + ((g - 1) % 20)) = 10
		      AND (DATE '2024-07-01' + ((g * 7) % 730)) >= DATE '2025-07-01'
		      AND (DATE '2024-07-01' + ((g * 7) % 730)) <  DATE '2025-08-01')
		THEN format('{"metric1":%s}', round((4.0 + (g % 61) * 0.1)::numeric, 1))::jsonb
		WHEN g % 50 = 0
		THEN format('{"metric1":%s}', round((4.0 + (g % 61) * 0.1)::numeric, 1))::jsonb
		WHEN g % 25 = 0
		  OR ((1 + ((g - 1) % 20)) = 9
		      AND (DATE '2024-07-01' + ((g * 7) % 730)) >= DATE '2025-08-01'
		      AND (DATE '2024-07-01' + ((g * 7) % 730)) <  DATE '2025-09-01')
		THEN format('{"overall":%s}', round((4.0 + (g % 61) * 0.1)::numeric, 1))::jsonb
		ELSE format('{"overall":%s,"metric1":%s}',
			round((4.0 + (g % 61) * 0.1)::numeric, 1),
			round((4.0 + ((g * 5) % 61) * 0.1)::numeric, 1))::jsonb
	END AS doc
FROM generate_series(1, 36864) g
UNION ALL
SELECT 36865, 21, 1, DATE '2025-07-15', TIMESTAMPTZ '2026-01-15 00:00:00Z', '{"overall":7.5,"metric1":6.5}'::jsonb
UNION ALL
SELECT 36866, 21, 1, DATE '2025-08-15', TIMESTAMPTZ '2026-01-15 00:00:00Z', '{"overall":8.5,"metric1":7.5}'::jsonb;

VACUUM (FREEZE, ANALYZE) entity_clusters, acct_links, facts;

CREATE INDEX facts_10c3_col ON facts USING sift_col (
	id, entity_id, src_id, event_date, deleted_at, doc
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'doc.* float8',
	buckets = 'doc.*: [6.0, 8.0]',
	track_changes = 'ctid',
	scope = 'cluster_id: entity_id -> entity_clusters(entity_id, cluster_id) using entity_clusters_active_pairs max_multiplicity(3); acct_id: entity_id -> acct_links(entity_id, acct_id) using acct_links_ent_pairs | acct_links(cluster_id, acct_id) using acct_links_cluster_pairs via entity_clusters(cluster_id, entity_id) using entity_clusters_active_pairs max_multiplicity(3)'
);

-- Verify SIFT_SMETA_DSETS (1 << 19 = 524288) and SIFT_SMETA_ENTITY_MONTH (1 << 15 = 32768)
SELECT
	(('x' || lpad((regexp_match(sift._test_f2_scope_info('facts_10c3_col', 0), 'flags=([0-9a-f]+)'))[1], 8, '0'))::bit(32)::int & 524288) <> 0 AS has_dsets_flag,
	(('x' || lpad((regexp_match(sift._test_f2_scope_info('facts_10c3_col', 0), 'flags=([0-9a-f]+)'))[1], 8, '0'))::bit(32)::int & 32768) <> 0 AS has_em_flag;

CREATE FUNCTION pg_temp.check_10c3(label text, q text, want_sum int DEFAULT -1, want_mem int DEFAULT -1)
RETURNS TABLE(test_name text, parity_ok bool, scope_summary int, scope_member int)
LANGUAGE plpgsql AS $$
DECLARE
	l text;
	n_sum int := 0;
	n_mem int := 0;
	sift_ans text;
	pg_ans text;
BEGIN
	PERFORM set_config('sift.enable_scan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.enable_col_scan', 'on', true);

	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		IF l ~ 'Scope Source:\s*Stored summary' THEN n_sum := n_sum + 1; END IF;
		IF l ~ 'Scope Source:\s*Member scan' THEN n_mem := n_mem + 1; END IF;
	END LOOP;

	EXECUTE 'SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (' || q || ') t' INTO sift_ans;

	PERFORM set_config('sift.enable_scan', 'off', true);
	PERFORM set_config('sift.enable_agg', 'off', true);
	PERFORM set_config('sift.enable_col_scan', 'off', true);
	EXECUTE 'SELECT coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''') FROM (' || q || ') t' INTO pg_ans;

	PERFORM set_config('sift.enable_scan', 'on', true);
	PERFORM set_config('sift.enable_agg', 'on', true);
	PERFORM set_config('sift.enable_col_scan', 'on', true);

	IF sift_ans IS DISTINCT FROM pg_ans THEN
		RAISE EXCEPTION '% parity mismatch:\nsift=%\npg=%', label, sift_ans, pg_ans;
	END IF;
	IF want_sum >= 0 AND n_sum <> want_sum THEN
		RAISE EXCEPTION '% expected Stored summary=%, got % (mem=%)', label, want_sum, n_sum, n_mem;
	END IF;
	IF want_mem >= 0 AND n_mem <> want_mem THEN
		RAISE EXCEPTION '% expected Member scan=%, got % (sum=%)', label, want_mem, n_mem, n_sum;
	END IF;
	RETURN QUERY SELECT label, true, n_sum, n_mem;
END $$;

CREATE FUNCTION pg_temp.run_10c3_suite(phase text, is_f2 boolean DEFAULT true, is_dirty boolean DEFAULT false)
RETURNS TABLE(test_name text, parity_ok bool, scope_summary int, scope_member int)
LANGUAGE sql AS $suite$
	SELECT * FROM pg_temp.check_10c3(phase || '_C0c_ctrl_scope_base', $q$
		SELECT 'current' AS period,
		       round(avg((f.doc ->> 'overall')::float8)::numeric, 6),
		       count(f.id) FILTER (WHERE (f.doc ->> 'overall')::float8 >= 8.0),
		       count(DISTINCT f.entity_id)
		FROM facts f
		WHERE f.deleted_at IS NULL
		  AND f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30'
		  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
	$q$, CASE WHEN is_f2 THEN 1 ELSE -1 END, CASE WHEN is_f2 THEN 0 ELSE -1 END)
	UNION ALL
	SELECT * FROM pg_temp.check_10c3(phase || '_T3a_scope_dist_filter_base', $q$
		SELECT 'current' AS period,
		       round(avg((f.doc ->> 'overall')::float8)::numeric, 6),
		       count(f.id) FILTER (WHERE (f.doc ->> 'overall')::float8 >= 8.0),
		       count(f.id) FILTER (WHERE (f.doc ->> 'overall')::float8 < 6.0),
		       count(DISTINCT f.entity_id) FILTER (WHERE (f.doc ->> 'overall')::float8 IS NOT NULL)
		FROM facts f
		WHERE f.deleted_at IS NULL
		  AND f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30'
		  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
		UNION ALL
		SELECT 'prev' AS period,
		       round(avg((f.doc ->> 'overall')::float8)::numeric, 6),
		       count(f.id) FILTER (WHERE (f.doc ->> 'overall')::float8 >= 8.0),
		       count(f.id) FILTER (WHERE (f.doc ->> 'overall')::float8 < 6.0),
		       count(DISTINCT f.entity_id) FILTER (WHERE (f.doc ->> 'overall')::float8 IS NOT NULL)
		FROM facts f
		WHERE f.deleted_at IS NULL
		  AND f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'
		  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
	$q$, CASE WHEN is_f2 THEN 2 ELSE -1 END, CASE WHEN is_f2 THEN 0 ELSE -1 END)
	UNION ALL
	SELECT * FROM pg_temp.check_10c3(phase || '_T3b_scope_month_shifted_yoy', $q$
		SELECT 'current' AS period,
		       date_trunc('month', f.event_date)::date AS bdate,
		       round(avg((f.doc ->> 'overall')::float8)::numeric, 6),
		       count(f.id) FILTER (WHERE (f.doc ->> 'overall')::float8 >= 8.0),
		       count(DISTINCT f.entity_id) AS dist_all,
		       count(DISTINCT f.entity_id) FILTER (WHERE (f.doc ->> 'overall')::float8 IS NOT NULL) AS dist_nn
		FROM facts f
		WHERE f.deleted_at IS NULL
		  AND f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30'
		  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
		GROUP BY 2
		UNION ALL
		SELECT 'prev' AS period,
		       ((date_trunc('month', f.event_date)::date + INTERVAL '1 year')::date) AS bdate,
		       round(avg((f.doc ->> 'overall')::float8)::numeric, 6),
		       count(f.id) FILTER (WHERE (f.doc ->> 'overall')::float8 >= 8.0),
		       count(DISTINCT f.entity_id) AS dist_all,
		       count(DISTINCT f.entity_id) FILTER (WHERE (f.doc ->> 'overall')::float8 IS NOT NULL) AS dist_nn
		FROM facts f
		WHERE f.deleted_at IS NULL
		  AND f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'
		  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
		GROUP BY 2
	$q$, CASE WHEN is_f2 THEN 2 ELSE -1 END, CASE WHEN is_f2 THEN 0 ELSE -1 END)
	UNION ALL
	SELECT * FROM pg_temp.check_10c3(phase || '_T3c_scope_perset_cluster_month', $q$
		SELECT 'current' AS period, ec.cluster_id,
		       date_trunc('month', f.event_date)::date AS bdate,
		       round(avg((f.doc ->> 'overall')::float8)::numeric, 6),
		       count(f.id) FILTER (WHERE (f.doc ->> 'overall')::float8 >= 8.0),
		       count(DISTINCT f.entity_id) FILTER (WHERE (f.doc ->> 'overall')::float8 IS NOT NULL)
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.deleted_at IS NULL
		WHERE f.deleted_at IS NULL
		  AND f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30'
		  AND ec.cluster_id IN (1, 2)
		GROUP BY 2, 3
		UNION ALL
		SELECT 'prev' AS period, ec.cluster_id,
		       ((date_trunc('month', f.event_date)::date + INTERVAL '1 year')::date) AS bdate,
		       round(avg((f.doc ->> 'overall')::float8)::numeric, 6),
		       count(f.id) FILTER (WHERE (f.doc ->> 'overall')::float8 >= 8.0),
		       count(DISTINCT f.entity_id) FILTER (WHERE (f.doc ->> 'overall')::float8 IS NOT NULL)
		FROM facts f
		JOIN entity_clusters ec ON ec.entity_id = f.entity_id AND ec.deleted_at IS NULL
		WHERE f.deleted_at IS NULL
		  AND f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'
		  AND ec.cluster_id IN (1, 2)
		GROUP BY 2, 3
	$q$, CASE WHEN is_f2 AND NOT is_dirty THEN 2 ELSE -1 END, CASE WHEN is_f2 AND NOT is_dirty THEN 0 ELSE -1 END)
	UNION ALL
	SELECT * FROM pg_temp.check_10c3(phase || '_T3d_scope_perset_entity_month', $q$
		SELECT 'current' AS period, f.entity_id,
		       date_trunc('month', f.event_date)::date AS bdate,
		       round(avg((f.doc ->> 'overall')::float8)::numeric, 6),
		       count(f.id) FILTER (WHERE (f.doc ->> 'overall')::float8 >= 8.0),
		       count(DISTINCT f.entity_id) FILTER (WHERE (f.doc ->> 'overall')::float8 IS NOT NULL)
		FROM facts f
		WHERE f.deleted_at IS NULL
		  AND f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30'
		  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
		GROUP BY 2, 3
		UNION ALL
		SELECT 'prev' AS period, f.entity_id,
		       ((date_trunc('month', f.event_date)::date + INTERVAL '1 year')::date) AS bdate,
		       round(avg((f.doc ->> 'overall')::float8)::numeric, 6),
		       count(f.id) FILTER (WHERE (f.doc ->> 'overall')::float8 >= 8.0),
		       count(DISTINCT f.entity_id) FILTER (WHERE (f.doc ->> 'overall')::float8 IS NOT NULL)
		FROM facts f
		WHERE f.deleted_at IS NULL
		  AND f.event_date >= '2024-07-01' AND f.event_date <= '2025-06-30'
		  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
		GROUP BY 2, 3
	$q$, CASE WHEN is_f2 AND NOT is_dirty THEN 2 ELSE -1 END, CASE WHEN is_f2 AND NOT is_dirty THEN 0 ELSE -1 END)
	UNION ALL
	SELECT * FROM pg_temp.check_10c3(phase || '_T3e_scope_2leg_acct', $q$
		SELECT 'current' AS period,
		       round(avg((f.doc ->> 'overall')::float8)::numeric, 6),
		       count(f.id) FILTER (WHERE (f.doc ->> 'overall')::float8 >= 8.0),
		       count(DISTINCT f.entity_id) FILTER (WHERE (f.doc ->> 'overall')::float8 IS NOT NULL)
		FROM facts f
		WHERE f.deleted_at IS NULL
		  AND f.event_date >= '2025-07-01' AND f.event_date <= '2026-06-30'
		  AND f.entity_id IN (
		      SELECT al.entity_id FROM acct_links al WHERE al.deleted_at IS NULL AND al.acct_id = 45 AND al.entity_id IS NOT NULL
		      UNION
		      SELECT ec.entity_id FROM acct_links al JOIN entity_clusters ec ON ec.cluster_id = al.cluster_id AND ec.deleted_at IS NULL WHERE al.deleted_at IS NULL AND al.acct_id = 45
		  )
	$q$, CASE WHEN is_f2 THEN 1 ELSE -1 END, CASE WHEN is_f2 THEN 0 ELSE -1 END);
$suite$;

-- 1. Settled baseline (F2)
SELECT * FROM pg_temp.run_10c3_suite('settled', true, false);

-- Explicit verification of the T3b 2025-07 null-measure entity trap (dist_all=10 vs dist_nn=9)
SELECT date_trunc('month', f.event_date)::date AS bdate,
       count(DISTINCT f.entity_id) AS dist_all,
       count(DISTINCT f.entity_id) FILTER (WHERE (f.doc ->> 'overall')::float8 IS NOT NULL) AS dist_nn
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-07-31'
  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
GROUP BY 1;

-- Tier 2 SEC_SCOPE_ENTITY_MONTH exact fallback on secondary measure metric1 (entity 9 lacks metric1 in 2025-08 -> dist_all=10, dist_m1=9)
SELECT * FROM pg_temp.check_10c3('tier2_metric1_month', $q$
	SELECT date_trunc('month', f.event_date)::date AS bdate,
	       count(DISTINCT f.entity_id) AS dist_all,
	       count(DISTINCT f.entity_id) FILTER (WHERE (f.doc ->> 'metric1')::float8 IS NOT NULL) AS dist_m1
	FROM facts f
	WHERE f.deleted_at IS NULL
	  AND f.event_date >= '2025-08-01' AND f.event_date <= '2025-08-31'
	  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
	GROUP BY 1
$q$, 1, 0);

-- Shifted month variants (- INTERVAL, INTERVAL + date timestamp output, perset=entity without month)
SELECT * FROM pg_temp.check_10c3('shift_minus_2m', $q$
	SELECT (date_trunc('month', f.event_date)::date - INTERVAL '2 months')::date AS bdate,
	       count(*) AS n
	FROM facts f
	WHERE f.deleted_at IS NULL
	  AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-09-30'
	  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
	GROUP BY 1
$q$, 1, 0);

SELECT * FROM pg_temp.check_10c3('shift_commuted_ts', $q$
	SELECT (INTERVAL '1 year' + date_trunc('month', f.event_date)::date) AS bts,
	       count(*) AS n
	FROM facts f
	WHERE f.deleted_at IS NULL
	  AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-09-30'
	  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
	GROUP BY 1
$q$, 1, 0);

SELECT * FROM pg_temp.check_10c3('perset_entity_alltime_and_keycol', $q$
	SELECT f.entity_id,
	       round(avg((f.doc ->> 'overall')::float8)::numeric, 6),
	       count(DISTINCT f.entity_id) FILTER (WHERE (f.doc ->> 'overall')::float8 IS NOT NULL)
	FROM facts f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
	GROUP BY 1
$q$, 1, 0);

CREATE FUNCTION pg_temp.run_10c3_fixes(phase text, is_f2 boolean DEFAULT true)
RETURNS TABLE(test_name text, parity_ok bool, scope_summary int, scope_member int)
LANGUAGE sql AS $fixes$
	SELECT * FROM pg_temp.check_10c3(phase || '_zero_shift_date_cast', $q$
		SELECT (date_trunc('month', f.event_date) + INTERVAL '0 days')::date AS bdate,
		       count(*) AS n
		FROM facts f
		WHERE f.deleted_at IS NULL
		  AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-09-30'
		  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
		GROUP BY 1
	$q$, CASE WHEN is_f2 THEN 1 ELSE -1 END, CASE WHEN is_f2 THEN 0 ELSE -1 END)
	UNION ALL
	SELECT * FROM pg_temp.check_10c3(phase || '_zero_shift_date_pl_iv', $q$
		SELECT (date_trunc('month', f.event_date)::date + INTERVAL '0 days') AS bts,
		       count(*) AS n
		FROM facts f
		WHERE f.deleted_at IS NULL
		  AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-09-30'
		  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
		GROUP BY 1
	$q$, CASE WHEN is_f2 THEN 1 ELSE -1 END, CASE WHEN is_f2 THEN 0 ELSE -1 END)
	UNION ALL
	SELECT * FROM pg_temp.check_10c3(phase || '_zero_shift_folded_1m', $q$
		SELECT (date_trunc('month', f.event_date) + (INTERVAL '1 month' - INTERVAL '1 month'))::date AS bdate,
		       count(*) AS n
		FROM facts f
		WHERE f.deleted_at IS NULL
		  AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-09-30'
		  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
		GROUP BY 1
	$q$, CASE WHEN is_f2 THEN 1 ELSE -1 END, CASE WHEN is_f2 THEN 0 ELSE -1 END)
	UNION ALL
	SELECT * FROM pg_temp.check_10c3(phase || '_zero_shift_chain_1m', $q$
		SELECT (date_trunc('month', f.event_date) + INTERVAL '1 month' - INTERVAL '1 month')::date AS bdate,
		       count(*) AS n
		FROM facts f
		WHERE f.deleted_at IS NULL
		  AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-09-30'
		  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
		GROUP BY 1
	$q$, -1, -1)
	UNION ALL
	SELECT * FROM pg_temp.check_10c3(phase || '_dual_excl_perset_entity', $q$
		SELECT f.entity_id,
		       round(avg((f.doc ->> 'overall')::float8)::numeric, 6),
		       count(*) AS n
		FROM facts f
		WHERE f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
		GROUP BY 1
	$q$, CASE WHEN is_f2 THEN 1 ELSE -1 END, CASE WHEN is_f2 THEN 0 ELSE -1 END)
	UNION ALL
	SELECT * FROM pg_temp.check_10c3(phase || '_dual_excl_perset_entity_month', $q$
		SELECT f.entity_id,
		       date_trunc('month', f.event_date)::date AS bdate,
		       round(avg((f.doc ->> 'overall')::float8)::numeric, 6),
		       count(*) AS n
		FROM facts f
		WHERE f.event_date >= '2025-07-01' AND f.event_date <= '2025-09-30'
		  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
		GROUP BY 1, 2
	$q$, CASE WHEN is_f2 THEN 1 ELSE -1 END, CASE WHEN is_f2 THEN 0 ELSE -1 END);
$fixes$;

-- Verify SIFT_SMETA_DUAL_EXCL (16384), zero-interval shift outputs, and soft-deleted-only entity 21 inclusion
SELECT (('x' || lpad((regexp_match(sift._test_f2_scope_info('facts_10c3_col', 0), 'flags=([0-9a-f]+)'))[1], 8, '0'))::bit(32)::int & 16384) <> 0 AS has_dual_excl_flag;
SELECT * FROM pg_temp.run_10c3_fixes('settled', true);
SELECT (date_trunc('month', f.event_date) + INTERVAL '0 days')::date AS bdate,
       count(*) AS n
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-09-30'
  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
GROUP BY 1 ORDER BY 1;
SELECT (date_trunc('month', f.event_date)::date + INTERVAL '0 days') AS bts,
       count(*) AS n
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-09-30'
  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
GROUP BY 1 ORDER BY 1;
SELECT f.entity_id, count(*) AS n
FROM facts f
WHERE f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
GROUP BY 1 HAVING f.entity_id = 21;
SELECT f.entity_id, date_trunc('month', f.event_date)::date AS bdate, count(*) AS n
FROM facts f
WHERE f.event_date >= '2025-07-01' AND f.event_date <= '2025-09-30'
  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
GROUP BY 1, 2 HAVING f.entity_id = 21 ORDER BY 2;

-- Pure pair-edit overlay parity on clean summary (T3d stays on Stored summary=2)
INSERT INTO entity_clusters (entity_id, cluster_id) VALUES (18, 1);
SELECT * FROM pg_temp.run_10c3_suite('pair_edit_only', true, false);
DELETE FROM entity_clusters WHERE entity_id = 18 AND cluster_id = 1;

-- 2. Live L0 INSERT + DELETE (DV dirty only -> T3d stays on Stored summary=2)
INSERT INTO facts VALUES
	(40001, 10, 1, DATE '2025-07-20', NULL, '{"overall":9.5,"metric1":8.5}'::jsonb),
	(40002, 18, 1, DATE '2025-08-15', NULL, '{"metric1":7.0}'::jsonb);
DELETE FROM facts WHERE id = 100;
SELECT * FROM pg_temp.run_10c3_suite('l0_dv_only', true, false);

-- Plus live pair edit on top of dirty DV (exact fallback parity)
INSERT INTO entity_clusters (entity_id, cluster_id) VALUES (18, 1);
SELECT * FROM pg_temp.run_10c3_suite('l0_pair_dirty', true, true);

-- Boundary date shift parity (bucket shifted to END_TIMESTAMP - 1 day = 294276-12-31)
INSERT INTO facts VALUES (40003, 1, 1, DATE '294275-12-15', NULL, '{"overall":8.0}'::jsonb);
SELECT * FROM pg_temp.check_10c3('boundary_date_shift_parity', $q$
	SELECT ((date_trunc('month', f.event_date)::date + INTERVAL '1 year 30 days')::date) AS bdate,
	       count(*) AS n
	FROM facts f
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM entity_clusters WHERE deleted_at IS NULL AND cluster_id = 1)
	GROUP BY 1
$q$);
DELETE FROM facts WHERE id = 40003;

-- Clean up live changes + VACUUM to verify post-vacuum overlay parity on T3a..T3e
DELETE FROM entity_clusters WHERE entity_id = 18 AND cluster_id = 1;
DELETE FROM facts WHERE id IN (40001, 40002);
VACUUM facts;
SELECT * FROM pg_temp.run_10c3_suite('post_vacuum', true, false);

-- 3. Format 1.0 parity verification
DROP INDEX facts_10c3_col;
SET sift.test_create_format1 = on;
CREATE INDEX facts_10c3_col_f1 ON facts USING sift_col (
	id, entity_id, src_id, event_date, deleted_at, doc
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'doc.* float8',
	buckets = 'doc.*: [6.0, 8.0]',
	track_changes = 'ctid',
	scope = 'cluster_id: entity_id -> entity_clusters(entity_id, cluster_id) using entity_clusters_active_pairs max_multiplicity(3); acct_id: entity_id -> acct_links(entity_id, acct_id) using acct_links_ent_pairs | acct_links(cluster_id, acct_id) using acct_links_cluster_pairs via entity_clusters(cluster_id, entity_id) using entity_clusters_active_pairs max_multiplicity(3)'
);
SELECT * FROM pg_temp.run_10c3_suite('f1_parity', false, false);
SELECT * FROM pg_temp.run_10c3_fixes('f1_parity', false);

DROP TABLE facts, entity_clusters, acct_links;

-- 4. Fix I: preserve SEC_SCOPE_ENTITY_MONTH across multi-entity unassigned/clustered granules
CREATE TABLE _ghi_clusters (
	entity_id int NOT NULL,
	cluster_id int NOT NULL,
	deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX _ghi_clusters_pairs ON _ghi_clusters (entity_id, cluster_id) WHERE deleted_at IS NULL;

CREATE TABLE _ghi_facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamp,
	doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

-- 30 entities (1..10 in cluster 1; 11..30 unassigned sharing multi-entity granule boundaries), 7,200 live rows
INSERT INTO _ghi_clusters SELECT e, 1, NULL FROM generate_series(1, 10) e;
INSERT INTO _ghi_facts
SELECT
	g,
	((g - 1) / 240) + 1,
	DATE '2025-01-01' + (((g - 1) % 3) * 31) + ((g - 1) % 25),
	NULL,
	CASE WHEN g = 1
	     THEN jsonb_build_object('overall', 5.0::float8)
	     ELSE jsonb_build_object('overall', ((g % 10) + 1)::float8, 'metric1', ((g % 8) + 2)::float8)
	END
FROM generate_series(1, 7200) g;

VACUUM (FREEZE, ANALYZE) _ghi_facts, _ghi_clusters;

SET sift.test_create_format1 = off;
CREATE INDEX _ghi_facts_sift ON _ghi_facts USING sift_col (
	id, entity_id, event_date, deleted_at, doc
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'doc.* float8',
	buckets = 'doc.*: [6.0, 8.0]',
	track_changes = 'ctid',
	scope = 'cluster_id: entity_id -> _ghi_clusters(entity_id, cluster_id) using _ghi_clusters_pairs max_multiplicity(3)'
);

-- Verify SIFT_SMETA_ENTITY_MONTH (32768) is preserved
SELECT
	(('x' || lpad((regexp_match(sift._test_f2_scope_info('_ghi_facts_sift', 0), 'flags=([0-9a-f]+)'))[1], 8, '0'))::bit(32)::int & 32768) <> 0 AS ghi_has_em_flag;

SELECT * FROM pg_temp.check_10c3('I1_scope_perset_entity_month_unassigned', $q$
	SELECT f.entity_id, date_trunc('month', f.event_date)::date AS bdate,
	       round(avg((f.doc ->> 'overall')::float8)::numeric, 4) AS val, count(*) AS cnt
	FROM _ghi_facts f
	WHERE f.deleted_at IS NULL
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-31'
	  AND f.entity_id IN (SELECT c.entity_id FROM _ghi_clusters c WHERE c.deleted_at IS NULL AND c.cluster_id = 1)
	GROUP BY 1, 2
$q$, 1, 0)
UNION ALL
SELECT * FROM pg_temp.check_10c3('I2_scope_tier2_dist_unassigned', $q$
	SELECT date_trunc('month', f.event_date)::date AS bdate,
	       count(DISTINCT f.entity_id) FILTER (WHERE (f.doc ->> 'metric1')::float8 IS NOT NULL) AS dist_m1
	FROM _ghi_facts f
	WHERE f.deleted_at IS NULL
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-31'
	  AND f.entity_id IN (SELECT c.entity_id FROM _ghi_clusters c WHERE c.deleted_at IS NULL AND c.cluster_id = 1)
	GROUP BY 1
$q$, 1, 0);

-- Negative control 1: live pair-edit overlay adding previously unassigned entity 15
INSERT INTO _ghi_clusters (entity_id, cluster_id) VALUES (15, 1);
SELECT * FROM pg_temp.check_10c3('I1_pair_edit_unassigned_e15', $q$
	SELECT f.entity_id, date_trunc('month', f.event_date)::date AS bdate,
	       round(avg((f.doc ->> 'overall')::float8)::numeric, 4) AS val, count(*) AS cnt
	FROM _ghi_facts f
	WHERE f.deleted_at IS NULL
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-31'
	  AND f.entity_id IN (SELECT c.entity_id FROM _ghi_clusters c WHERE c.deleted_at IS NULL AND c.cluster_id = 1)
	GROUP BY 1, 2
$q$, 1, 0)
UNION ALL
SELECT * FROM pg_temp.check_10c3('I2_pair_edit_unassigned_e15', $q$
	SELECT date_trunc('month', f.event_date)::date AS bdate,
	       count(DISTINCT f.entity_id) FILTER (WHERE (f.doc ->> 'metric1')::float8 IS NOT NULL) AS dist_m1
	FROM _ghi_facts f
	WHERE f.deleted_at IS NULL
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-31'
	  AND f.entity_id IN (SELECT c.entity_id FROM _ghi_clusters c WHERE c.deleted_at IS NULL AND c.cluster_id = 1)
	GROUP BY 1
$q$, 0, 0);

-- Negative control 2: genuinely sparse table still drops SEC_SCOPE_ENTITY_MONTH cleanly
CREATE TABLE _ghi_sparse_facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamp,
	doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO _ghi_sparse_facts
SELECT
	g,
	((g - 1) % 1024) + 1,
	DATE '2025-01-01' + ((g % 2) * 31),
	NULL,
	CASE WHEN g = 1
	     THEN jsonb_build_object('overall', 5.0::float8)
	     ELSE jsonb_build_object('overall', ((g % 10) + 1)::float8, 'metric1', ((g % 8) + 2)::float8)
	END
FROM generate_series(1, 2048) g;
VACUUM (FREEZE, ANALYZE) _ghi_sparse_facts;

CREATE INDEX _ghi_sparse_sift ON _ghi_sparse_facts USING sift_col (
	id, entity_id, event_date, deleted_at, doc
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'doc.* float8',
	buckets = 'doc.*: [6.0, 8.0]',
	track_changes = 'ctid',
	scope = 'cluster_id: entity_id -> _ghi_clusters(entity_id, cluster_id) using _ghi_clusters_pairs max_multiplicity(3)'
);

SELECT
	(('x' || lpad((regexp_match(sift._test_f2_scope_info('_ghi_sparse_sift', 0), 'flags=([0-9a-f]+)'))[1], 8, '0'))::bit(32)::int & 32768) = 0 AS sparse_dropped_em_flag;

SELECT * FROM pg_temp.check_10c3('I_sparse_drop_parity_perset_em', $q$
	SELECT f.entity_id, date_trunc('month', f.event_date)::date AS bdate,
	       round(avg((f.doc ->> 'overall')::float8)::numeric, 4) AS val, count(*) AS cnt
	FROM _ghi_sparse_facts f
	WHERE f.deleted_at IS NULL
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-31'
	  AND f.entity_id IN (SELECT c.entity_id FROM _ghi_clusters c WHERE c.deleted_at IS NULL AND c.cluster_id = 1)
	GROUP BY 1, 2
$q$, 0, 0)
UNION ALL
SELECT * FROM pg_temp.check_10c3('I_sparse_drop_parity_tier2_dist', $q$
	SELECT date_trunc('month', f.event_date)::date AS bdate,
	       count(DISTINCT f.entity_id) FILTER (WHERE (f.doc ->> 'metric1')::float8 IS NOT NULL) AS dist_m1
	FROM _ghi_sparse_facts f
	WHERE f.deleted_at IS NULL
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-31'
	  AND f.entity_id IN (SELECT c.entity_id FROM _ghi_clusters c WHERE c.deleted_at IS NULL AND c.cluster_id = 1)
	GROUP BY 1
$q$, 0, 0);

-- Negative control 3: clustered SIFT_SMETA_CLUSTERED_11 multi-entity granules preserve SEC_SCOPE_ENTITY_MONTH
SELECT sift._test_scope_summary('compact_em', 1) LIKE '%failures=0' AS clustered_11_em_ok;

-- Format 1.0 parity for _ghi_facts
DROP INDEX _ghi_facts_sift;
SET sift.test_create_format1 = on;
CREATE INDEX _ghi_facts_sift_f1 ON _ghi_facts USING sift_col (
	id, entity_id, event_date, deleted_at, doc
) WITH (
	key_order = 'entity_id, event_date',
	paths = 'doc.* float8',
	buckets = 'doc.*: [6.0, 8.0]',
	track_changes = 'ctid',
	scope = 'cluster_id: entity_id -> _ghi_clusters(entity_id, cluster_id) using _ghi_clusters_pairs max_multiplicity(3)'
);
SELECT * FROM pg_temp.check_10c3('I1_f1_parity', $q$
	SELECT f.entity_id, date_trunc('month', f.event_date)::date AS bdate,
	       round(avg((f.doc ->> 'overall')::float8)::numeric, 4) AS val, count(*) AS cnt
	FROM _ghi_facts f
	WHERE f.deleted_at IS NULL
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-31'
	  AND f.entity_id IN (SELECT c.entity_id FROM _ghi_clusters c WHERE c.deleted_at IS NULL AND c.cluster_id = 1)
	GROUP BY 1, 2
$q$, 0, 1)
UNION ALL
SELECT * FROM pg_temp.check_10c3('I2_f1_parity', $q$
	SELECT date_trunc('month', f.event_date)::date AS bdate,
	       count(DISTINCT f.entity_id) FILTER (WHERE (f.doc ->> 'metric1')::float8 IS NOT NULL) AS dist_m1
	FROM _ghi_facts f
	WHERE f.deleted_at IS NULL
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-31'
	  AND f.entity_id IN (SELECT c.entity_id FROM _ghi_clusters c WHERE c.deleted_at IS NULL AND c.cluster_id = 1)
	GROUP BY 1
$q$, 0, 1);

DROP TABLE _ghi_sparse_facts, _ghi_facts, _ghi_clusters;
RESET TimeZone;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
