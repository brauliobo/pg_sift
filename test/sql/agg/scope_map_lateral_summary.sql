-- Track 10F-A: O(1) Sift Scope Summary for LATERAL jsonb_each(map) / jsonb_each_text(map)
--   P1: single-key / prefix filter on m.k with VALUES periods, bins, distinct id/entity
--   P2: complete-key unnest (<= 32 keys), derived (m.k) GROUP BY + VALUES periods
--   P3: scope dimension GROUP BY / WHERE / FILTER + VALUES periods + distinct entity
--   P4: live overlay (L0/DML/pair edits) + 1-key L0 flush / incremental refresh parity
--   N1: L0 slab / part introduces unstored map key ('extra_k') -> clean fallback & PG parity
--   N2: SIFT_COLTAG_JNULL ('{"overall": null}') & non-numeric value -> clean fallback & PG parity
--   N3: non-injective m.k derivation refuses COUNT(DISTINCT f.id), allows COUNT(DISTINCT entity_id) & additive aggs -> PG parity
\set ON_ERROR_STOP on
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET TimeZone = 'UTC';

CREATE FUNCTION pg_temp.check_10f(case_name text, idx regclass, q text, expect text)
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
		WHEN expect = 'parity' THEN true
		ELSE false
	END;
	test_case := case_name;
	ok := (a IS NOT DISTINCT FROM b) AND plan_ok;
	RETURN NEXT;
END $$;

-- =========================================================================
-- Section A: P1, P2, P3, P4 (overlay & 1-key L0 flush), N1 (unstored key)
-- =========================================================================
CREATE TABLE t_gm_10f (
	group_id int NOT NULL,
	entity_id int NOT NULL,
	deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX t_gm_10f_active ON t_gm_10f (entity_id, group_id) WHERE deleted_at IS NULL;
CREATE INDEX t_gm_10f_journal ON t_gm_10f USING sift_col (entity_id, group_id)
	WITH (track_changes = 'ctid') WHERE deleted_at IS NULL;
INSERT INTO t_gm_10f VALUES (10, 1, NULL), (10, 2, NULL), (10, 3, NULL), (20, 4, NULL);

CREATE TABLE t_facts_10f (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	src_id int NOT NULL,
	seg text,
	event_date date NOT NULL,
	deleted_at timestamp,
	metrics jsonb
) WITH (autovacuum_enabled = false);

INSERT INTO t_facts_10f
SELECT
	g,
	1 + ((g - 1) % 4),
	1 + ((g - 1) % 3),
	CASE (g % 2) WHEN 0 THEN 's0' ELSE 's1' END,
	DATE '2025-01-01' + ((g * 7) % 360),
	CASE WHEN g % 250 = 0 THEN TIMESTAMP '2025-06-01 00:00:00' ELSE NULL END,
	CASE
		WHEN g % 19 = 0 THEN jsonb_build_object(
			'overall', round((5.0 + (g % 6))::numeric, 1),
			'cat1_sub1', round((4.0 + (g % 7))::numeric, 1)
		)
		ELSE jsonb_build_object(
			'overall', round((5.0 + (g % 6))::numeric, 1),
			'cat1_sub1', round((4.0 + (g % 7))::numeric, 1),
			'cat2_sub2', round((6.0 + (g % 5))::numeric, 1)
		)
	END
FROM generate_series(1, 12000) g;

VACUUM (FREEZE, ANALYZE) t_gm_10f, t_facts_10f;

CREATE INDEX t_facts_10f_sift ON t_facts_10f USING sift_col
	(id, entity_id, src_id, seg, event_date, deleted_at, metrics)
WITH (
	key_order = 'entity_id, event_date',
	paths = 'metrics.* float8',
	buckets = 'metrics.*: [6.0, 8.0]',
	track_changes = 'ctid',
	scope = 'group_id: entity_id -> t_gm_10f(entity_id, group_id) using t_gm_10f_active max_multiplicity(3)'
);

SELECT * FROM pg_temp.check_10f('P1_single_key_or_prefix', 't_facts_10f_sift', $q$
	WITH periods AS (
		SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
		                      ('prev', daterange('2025-01-01', '2025-06-30', '[]'))) p(period, rng)
	)
	SELECT split_part(m.k, '_', 1) AS cat, nullif(split_part(m.k, '_', 2), '') AS sub, p.period,
	       round(avg((m.v #>> '{}')::float8)::numeric, 6),
	       count(DISTINCT f.id),
	       count(DISTINCT f.entity_id),
	       count(DISTINCT f.id) FILTER (WHERE (m.v #>> '{}')::float8 >= 8.0),
	       count(DISTINCT f.id) FILTER (WHERE (m.v #>> '{}')::float8 < 6.0)
	FROM t_facts_10f f
	JOIN periods p ON f.event_date <@ p.rng
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND (m.k = 'overall' OR m.k LIKE 'overall_%')
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	  AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31')
	    OR (f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30'))
	GROUP BY 1, 2, 3
	ORDER BY 1, 2 NULLS FIRST, 3
$q$, 'stored');

SELECT * FROM pg_temp.check_10f('P1b_each_text_aggs', 't_facts_10f_sift', $q$
	SELECT m.k,
	       round(avg(m.v::float8)::numeric, 6),
	       round(sum(m.v::float8)::numeric, 4),
	       min(m.v::float8),
	       max(m.v::float8),
	       count(*),
	       count(m.k),
	       count(m.v)
	FROM t_facts_10f f
	CROSS JOIN LATERAL jsonb_each_text(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND m.k = 'overall'
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1
$q$, 'stored');

SELECT * FROM pg_temp.check_10f('P1c_zero_match_ungrouped', 't_facts_10f_sift', $q$
	SELECT count(*), avg((m.v #>> '{}')::float8)
	FROM t_facts_10f f
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND m.k = 'nonexistent'
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
$q$, 'stored');

SELECT * FROM pg_temp.check_10f('P1c_zero_match_grouped', 't_facts_10f_sift', $q$
	SELECT m.k, count(*), avg((m.v #>> '{}')::float8)
	FROM t_facts_10f f
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND m.k = 'nonexistent'
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1
$q$, 'fallback');

SELECT * FROM pg_temp.check_10f('P2_complete_key_periods', 't_facts_10f_sift', $q$
	WITH periods AS (
		SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
		                      ('prev', daterange('2025-01-01', '2025-06-30', '[]'))) p(period, rng)
	)
	SELECT split_part(m.k, '_', 1) AS cat, nullif(split_part(m.k, '_', 2), '') AS sub, p.period,
	       round(avg((m.v #>> '{}')::float8)::numeric, 6),
	       count(DISTINCT f.id),
	       count(DISTINCT f.entity_id),
	       count(DISTINCT f.id) FILTER (WHERE (m.v #>> '{}')::float8 >= 8.0),
	       count(*) FILTER (WHERE (m.v #>> '{}')::float8 < 6.0)
	FROM t_facts_10f f
	JOIN periods p ON f.event_date <@ p.rng
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	  AND ((f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31')
	    OR (f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30'))
	GROUP BY 1, 2, 3
	ORDER BY 1, 2 NULLS FIRST, 3
$q$, 'stored');

SELECT * FROM pg_temp.check_10f('P3_dim_groupby_periods', 't_facts_10f_sift', $q$
	WITH periods AS (
		SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]'))) p(period, rng)
	)
	SELECT split_part(m.k, '_', 1) AS cat, nullif(split_part(m.k, '_', 2), '') AS sub, p.period, f.src_id,
	       round(avg((m.v #>> '{}')::float8)::numeric, 6),
	       count(DISTINCT f.id),
	       count(DISTINCT f.entity_id)
	FROM t_facts_10f f
	JOIN periods p ON f.event_date <@ p.rng
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-07-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1, 2, 3, 4
	ORDER BY 1, 2 NULLS FIRST, 3, 4
$q$, 'stored');

SELECT * FROM pg_temp.check_10f('P3b_dim_where_and_filter', 't_facts_10f_sift', $q$
	SELECT m.k, f.src_id,
	       round(avg((m.v #>> '{}')::float8)::numeric, 6),
	       count(DISTINCT f.id),
	       count(*) FILTER (WHERE f.seg = 's0'),
	       count(DISTINCT f.entity_id)
	FROM t_facts_10f f
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND f.seg IN ('s0', 's1')
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1, 2
	ORDER BY 1, 2
$q$, 'stored');

SELECT * FROM pg_temp.check_10f('P2b_coalesce_case_array_minmax_keys', 't_facts_10f_sift', $q$
	SELECT coalesce(nullif(split_part(m.k, '_', 1), ''), 'overall') AS cat,
	       CASE m.k WHEN 'overall' THEN 'ov' ELSE coalesce(nullif(split_part(m.k, '_', 2), ''), 'none') END AS sub,
	       ARRAY[m.k, 'tag'] AS arr,
	       least(m.k, 'cat2') AS lo,
	       greatest(m.k, 'a') AS hi,
	       round(avg((m.v #>> '{}')::float8)::numeric, 6),
	       count(DISTINCT f.entity_id)
	FROM t_facts_10f f
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1, 2, 3, 4, 5
	ORDER BY 1, 2, 3, 4, 5
$q$, 'stored');

-- Finding #2: IS NULL / CASE WHEN ... IS NULL bin filters must return 0 (never count missing keys)
SELECT * FROM pg_temp.check_10f('N4_is_null_bin_filter_zero', 't_facts_10f_sift', $q$
	SELECT m.k,
	       count(*) FILTER (WHERE (m.v #>> '{}')::float8 IS NULL) AS n_null,
	       count(CASE WHEN (m.v #>> '{}')::float8 IS NULL THEN 1 END) AS c_null,
	       count(*) FILTER (WHERE (m.v #>> '{}')::float8 IS NOT NULL) AS n_notnull
	FROM t_facts_10f f
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1
$q$, 'stored');

-- Finding #3: non-map aggregate sum(f.src_id) when ngroups != sp->nmap_active
SELECT * FROM pg_temp.check_10f('N5_non_map_agg_collapsed_slots_parity', 't_facts_10f_sift', $q$
	SELECT left(m.k, 1) AS k1,
	       round(avg((m.v #>> '{}')::float8)::numeric, 6),
	       sum(f.src_id)
	FROM t_facts_10f f
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1
$q$, 'parity');

-- Finding #4: >= 32 aggregates (34 aggs) must refuse map_each cleanly without UB
SELECT * FROM pg_temp.check_10f('N6_34_aggs_refuses_map_each', 't_facts_10f_sift', $q$
	SELECT m.k,
	       count(*), count(*), count(*), count(*), count(*), count(*), count(*), count(*),
	       count(*), count(*), count(*), count(*), count(*), count(*), count(*), count(*),
	       count(*), count(*), count(*), count(*), count(*), count(*), count(*), count(*),
	       count(*), count(*), count(*), count(*), count(*), count(*), count(*), count(*),
	       avg((m.v #>> '{}')::float8), sum((m.v #>> '{}')::float8)
	FROM t_facts_10f f
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1
$q$, 'fallback');

-- P4: live overlay (DML + DV + pair edit) + 1-key L0 flush + incremental VACUUM
INSERT INTO t_facts_10f VALUES
	(12001, 2, 1, 's0', DATE '2025-08-10', NULL, '{"overall": 9.5, "cat1_sub1": 7.5}'::jsonb),
	(12002, 4, 2, 's1', DATE '2025-08-11', NULL, '{"overall": 8.5, "cat2_sub2": 6.5}'::jsonb);
DELETE FROM t_facts_10f WHERE id = 1;
UPDATE t_gm_10f SET group_id = 10 WHERE entity_id = 4;

SELECT * FROM pg_temp.check_10f('P4_overlay_p1', 't_facts_10f_sift', $q$
	SELECT m.k,
	       round(avg((m.v #>> '{}')::float8)::numeric, 6), count(DISTINCT f.id), count(DISTINCT f.entity_id)
	FROM t_facts_10f f
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND m.k = 'overall'
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
$q$, 'overlay');

SELECT * FROM pg_temp.check_10f('P4_overlay_p2_additive', 't_facts_10f_sift', $q$
	SELECT split_part(m.k, '_', 1) AS cat, nullif(split_part(m.k, '_', 2), '') AS sub,
	       round(avg((m.v #>> '{}')::float8)::numeric, 6), count(DISTINCT f.id), count(*)
	FROM t_facts_10f f
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1, 2
	ORDER BY 1, 2 NULLS FIRST
$q$, 'overlay');

SELECT * FROM pg_temp.check_10f('P4_overlay_p2_dist_ent_fallback', 't_facts_10f_sift', $q$
	SELECT split_part(m.k, '_', 1) AS cat, nullif(split_part(m.k, '_', 2), '') AS sub,
	       round(avg((m.v #>> '{}')::float8)::numeric, 6), count(DISTINCT f.entity_id)
	FROM t_facts_10f f
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1, 2
	ORDER BY 1, 2 NULLS FIRST
$q$, 'fallback');

-- 300-row 1-key insert triggers L0 flush -> part with single const key -> overlay serves flushed part cleanly
INSERT INTO t_facts_10f
SELECT 20000 + g, 2, 1, 's0', DATE '2025-09-01' + (g % 20), NULL, '{"overall": 9.0}'::jsonb
FROM generate_series(1, 300) g;
VACUUM (ANALYZE) t_facts_10f;

SELECT * FROM pg_temp.check_10f('P4b_1key_l0_flush_vacuum_p2', 't_facts_10f_sift', $q$
	SELECT split_part(m.k, '_', 1) AS cat, nullif(split_part(m.k, '_', 2), '') AS sub,
	       round(avg((m.v #>> '{}')::float8)::numeric, 6), count(DISTINCT f.id), count(*)
	FROM t_facts_10f f
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1, 2
	ORDER BY 1, 2 NULLS FIRST
$q$, 'overlay');

-- N1 (Adversarial): L0 insert introduces unstored key 'extra_k' -> must fall back & preserve PG parity
INSERT INTO t_facts_10f VALUES
	(30001, 1, 1, 's0', DATE '2025-08-15', NULL, '{"extra_k": 7.5}'::jsonb);

SELECT * FROM pg_temp.check_10f('N1_unstored_key_in_l0', 't_facts_10f_sift', $q$
	SELECT m.k, round(avg((m.v #>> '{}')::float8)::numeric, 6), count(DISTINCT f.id)
	FROM t_facts_10f f
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1
	ORDER BY 1
$q$, 'fallback');

-- =========================================================================
-- Section B: 26-key complete map (proving widened SIFT_SCOPE_MEAS_CAP = 32)
-- =========================================================================
CREATE TABLE t_wide_10f (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO t_wide_10f
SELECT
	g,
	1 + (g % 3),
	DATE '2025-01-01' + (g % 180),
	(
		SELECT jsonb_object_agg('k' || lpad(k::text, 2, '0') || CASE WHEN k % 2 = 0 THEN '_a' ELSE '_b' END,
		                        round(((k + (g % 7)) * 0.5 + 1.0)::numeric, 1))
		FROM generate_series(0, 25) k
	)
FROM generate_series(1, 3600) g;

VACUUM (FREEZE, ANALYZE) t_wide_10f;

CREATE INDEX t_wide_10f_sift ON t_wide_10f USING sift_col (id, entity_id, event_date, metrics)
WITH (
	key_order = 'entity_id, event_date',
	paths = 'metrics.* float8',
	buckets = 'metrics.*: [6.0, 8.0]',
	track_changes = 'ctid',
	scope = 'group_id: entity_id -> t_gm_10f(entity_id, group_id) using t_gm_10f_active max_multiplicity(3)'
);

SELECT * FROM pg_temp.check_10f('P2_wide_26_keys', 't_wide_10f_sift', $q$
	SELECT split_part(m.k, '_', 1) AS cat, split_part(m.k, '_', 2) AS sub,
	       round(avg((m.v #>> '{}')::float8)::numeric, 6),
	       count(DISTINCT f.id),
	       count(DISTINCT f.entity_id),
	       count(DISTINCT f.id) FILTER (WHERE (m.v #>> '{}')::float8 >= 8.0)
	FROM t_wide_10f f
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1, 2
	ORDER BY 1, 2
$q$, 'stored');

-- =========================================================================
-- Section B2: Non-vacuous merged-slot COUNT(DISTINCT entity_id) & RTE_CTE periods
-- =========================================================================
CREATE TABLE t_merge_10f (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	src_id int NOT NULL,
	event_date date NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

-- Entity 1 has 'a_b' only, entity 2 has 'a_b_c' only, entity 3 has both;
-- merged key ('a','b') must count 3 distinct entities (not 2 + 2 = 4).
INSERT INTO t_merge_10f
SELECT
	g,
	1 + ((g - 1) % 3),
	1 + ((g - 1) % 2),
	DATE '2025-01-01' + (g % 360),
	CASE (1 + ((g - 1) % 3))
		WHEN 1 THEN jsonb_build_object('a_b', 4.0 + (g % 5))
		WHEN 2 THEN jsonb_build_object('a_b_c', 5.0 + (g % 5))
		ELSE jsonb_build_object('a_b', 6.0 + (g % 5), 'a_b_c', 7.0 + (g % 5))
	END
FROM generate_series(1, 2400) g;

VACUUM (FREEZE, ANALYZE) t_merge_10f;

CREATE INDEX t_merge_10f_sift ON t_merge_10f USING sift_col (id, entity_id, src_id, event_date, metrics)
WITH (
	key_order = 'entity_id, event_date',
	paths = 'metrics.* float8',
	track_changes = 'ctid',
	scope = 'group_id: entity_id -> t_gm_10f(entity_id, group_id) using t_gm_10f_active max_multiplicity(3)'
);

SELECT * FROM pg_temp.check_10f('P5_merged_slots_dist_ent_nonvacuous', 't_merge_10f_sift', $q$
	SELECT coalesce(split_part(m.k, '_', 1), 'none') AS cat,
	       split_part(m.k, '_', 2) AS sub,
	       round(avg((m.v #>> '{}')::float8)::numeric, 6),
	       count(DISTINCT f.entity_id),
	       count(*)
	FROM t_merge_10f f
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1, 2
	ORDER BY 1, 2
$q$, 'stored');

SELECT * FROM pg_temp.check_10f('P5b_merged_slots_dim_dist_ent', 't_merge_10f_sift', $q$
	SELECT split_part(m.k, '_', 1) AS cat,
	       split_part(m.k, '_', 2) AS sub,
	       f.src_id,
	       round(avg((m.v #>> '{}')::float8)::numeric, 6),
	       count(DISTINCT f.entity_id)
	FROM t_merge_10f f
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1, 2, 3
	ORDER BY 1, 2, 3
$q$, 'stored');

-- Multi-reference RTE_CTE periods: map_each.c resolves RTE_CTE -> VALUES;
-- Stored summary activation awaits Track 10G-A periods.c RTE_CTE support.
SELECT * FROM pg_temp.check_10f('P5c_rte_cte_periods_parity', 't_merge_10f_sift', $q$
	WITH periods AS (
		SELECT * FROM (VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]')),
		                      ('prev', daterange('2025-01-01', '2025-06-30', '[]'))) p(period, rng)
	),
	all_dates AS (SELECT period FROM periods)
	SELECT coalesce(split_part(m.k, '_', 1), 'none') AS cat,
	       split_part(m.k, '_', 2) AS sub,
	       p.period,
	       round(avg((m.v #>> '{}')::float8)::numeric, 6),
	       count(DISTINCT f.entity_id)
	FROM t_merge_10f f
	JOIN periods p ON f.event_date <@ p.rng
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2, 3
	ORDER BY 1, 2, 3
$q$, 'parity');

-- =========================================================================
-- Section C: Adversarial N2 (JNULL & non-numeric) and N3 (non-injective m.k)
-- =========================================================================
CREATE TABLE t_n3_10f (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO t_n3_10f
SELECT
	g,
	1 + (g % 3),
	DATE '2025-01-01' + (g % 90),
	jsonb_build_object('a_b', (g % 10) + 1.0, 'a_b_c', (g % 5) + 2.0)
FROM generate_series(1, 2400) g;

VACUUM (FREEZE, ANALYZE) t_n3_10f;

CREATE INDEX t_n3_10f_sift ON t_n3_10f USING sift_col (id, entity_id, event_date, metrics)
WITH (
	key_order = 'entity_id, event_date',
	paths = 'metrics.* float8',
	track_changes = 'ctid',
	scope = 'group_id: entity_id -> t_gm_10f(entity_id, group_id) using t_gm_10f_active max_multiplicity(3)'
);

SELECT * FROM pg_temp.check_10f('N3_non_injective_refuses_dist_id', 't_n3_10f_sift', $q$
	SELECT split_part(m.k, '_', 1) AS cat, split_part(m.k, '_', 2) AS sub,
	       avg((m.v #>> '{}')::float8), count(DISTINCT f.id)
	FROM t_n3_10f f
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2
$q$, 'fallback');

SELECT * FROM pg_temp.check_10f('N3_non_injective_allows_dist_ent', 't_n3_10f_sift', $q$
	SELECT split_part(m.k, '_', 1) AS cat, split_part(m.k, '_', 2) AS sub,
	       avg((m.v #>> '{}')::float8), count(DISTINCT f.entity_id)
	FROM t_n3_10f f
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2
$q$, 'stored');

SELECT * FROM pg_temp.check_10f('N3_non_injective_allows_additive', 't_n3_10f_sift', $q$
	SELECT split_part(m.k, '_', 1) AS cat, split_part(m.k, '_', 2) AS sub,
	       round(avg((m.v #>> '{}')::float8)::numeric, 6),
	       round(sum((m.v #>> '{}')::float8)::numeric, 4),
	       min((m.v #>> '{}')::float8),
	       max((m.v #>> '{}')::float8),
	       count(*)
	FROM t_n3_10f f
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2
$q$, 'stored');

-- N2: jsonb 'null' (SIFT_COLTAG_JNULL) & non-numeric strings
CREATE TABLE t_n2_10f (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO t_n2_10f
SELECT
	g,
	1 + (g % 3),
	DATE '2025-01-01' + (g % 90),
	CASE
		WHEN g % 10 = 0 THEN '{"overall": null}'::jsonb
		ELSE jsonb_build_object('overall', (g % 10) + 1.0)
	END
FROM generate_series(1, 2400) g;

VACUUM (FREEZE, ANALYZE) t_n2_10f;

CREATE INDEX t_n2_10f_sift ON t_n2_10f USING sift_col (id, entity_id, event_date, metrics)
WITH (
	key_order = 'entity_id, event_date',
	paths = 'metrics.* float8',
	track_changes = 'ctid',
	scope = 'group_id: entity_id -> t_gm_10f(entity_id, group_id) using t_gm_10f_active max_multiplicity(3)'
);

SELECT * FROM pg_temp.check_10f('N2_jnull_falls_back_exact_count_vs_avg', 't_n2_10f_sift', $q$
	SELECT m.k,
	       round(avg((m.v #>> '{}')::float8)::numeric, 6),
	       count(DISTINCT f.id),
	       count(*)
	FROM t_n2_10f f
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1
$q$, 'fallback');

INSERT INTO t_n2_10f VALUES (5001, 1, DATE '2025-02-01', '{"overall": "bad"}'::jsonb);
VACUUM (ANALYZE) t_n2_10f;

SELECT * FROM pg_temp.check_10f('N2_nonnumeric_falls_back', 't_n2_10f_sift', $q$
	SELECT m.k, count(*)
	FROM t_n2_10f f
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1
$q$, 'fallback');

-- Finding #5: empty-string JSONB key '' must NOT mark complete=1 or drop '' rows
CREATE TABLE t_empty_key_10f (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO t_empty_key_10f
SELECT g, 1 + (g % 3), DATE '2025-01-01' + (g % 90),
       jsonb_build_object('', (g % 5) + 1.0, 'overall', (g % 7) + 2.0)
FROM generate_series(1, 300) g;
VACUUM (FREEZE, ANALYZE) t_empty_key_10f;
CREATE INDEX t_empty_key_10f_sift ON t_empty_key_10f USING sift_col (id, entity_id, event_date, metrics)
WITH (
	key_order = 'entity_id, event_date',
	paths = 'metrics.* float8',
	track_changes = 'ctid',
	scope = 'group_id: entity_id -> t_gm_10f(entity_id, group_id) using t_gm_10f_active max_multiplicity(3)'
);
SELECT * FROM pg_temp.check_10f('N7_empty_key_not_dropped', 't_empty_key_10f_sift', $q$
	SELECT m.k, count(*), sum((m.v #>> '{}')::float8)
	FROM t_empty_key_10f f
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1
	ORDER BY 1
$q$, 'fallback');

-- Finding #7: narrower/incompatible casts must preserve 22P02 / 22003 errors
CREATE TABLE t_cast_10f (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO t_cast_10f
SELECT g, 1 + (g % 3), DATE '2025-01-01' + (g % 30),
       CASE WHEN g = 1 THEN '{"overall": 5.5}'::jsonb
            WHEN g = 2 THEN '{"overall": 1e300}'::jsonb
            ELSE jsonb_build_object('overall', (g % 5) + 1.0) END
FROM generate_series(1, 100) g;
VACUUM (FREEZE, ANALYZE) t_cast_10f;
CREATE INDEX t_cast_10f_sift ON t_cast_10f USING sift_col (id, entity_id, event_date, metrics)
WITH (
	key_order = 'entity_id, event_date',
	paths = 'metrics.* float8',
	buckets = 'metrics.*: [6.0, 8.0]',
	track_changes = 'ctid',
	scope = 'group_id: entity_id -> t_gm_10f(entity_id, group_id) using t_gm_10f_active max_multiplicity(3)'
);

CREATE TABLE t_int_cast_10f (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO t_int_cast_10f
SELECT g, 1 + (g % 3), DATE '2025-01-01' + (g % 30),
       jsonb_build_object('overall', 100000 + g)
FROM generate_series(1, 100) g;
VACUUM (FREEZE, ANALYZE) t_int_cast_10f;
CREATE INDEX t_int_cast_10f_sift ON t_int_cast_10f USING sift_col (id, entity_id, event_date, metrics)
WITH (
	key_order = 'entity_id, event_date',
	paths = 'metrics.* int8',
	track_changes = 'ctid',
	scope = 'group_id: entity_id -> t_gm_10f(entity_id, group_id) using t_gm_10f_active max_multiplicity(3)'
);

CREATE FUNCTION pg_temp.check_10f_err(case_name text, q text, want_sqlstate text)
RETURNS TABLE (test_case text, ok boolean) LANGUAGE plpgsql AS $$
DECLARE got_sift text := 'OK'; got_pg text := 'OK';
BEGIN
	BEGIN
		SET LOCAL sift.enable_agg = on;
		EXECUTE q;
	EXCEPTION WHEN OTHERS THEN
		got_sift := SQLSTATE;
	END;
	BEGIN
		SET LOCAL sift.enable_agg = off;
		EXECUTE q;
	EXCEPTION WHEN OTHERS THEN
		got_pg := SQLSTATE;
	END;
	test_case := case_name;
	ok := (got_sift = want_sqlstate AND got_pg = want_sqlstate);
	RETURN NEXT;
END $$;

SELECT * FROM pg_temp.check_10f_err('N8_float8_cast_int4_22P02', $q$
	SELECT m.k, count((m.v #>> '{}')::int4) FROM t_cast_10f f CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10) GROUP BY 1
$q$, '22P02');
SELECT * FROM pg_temp.check_10f_err('N8_float8_cast_float4_22003', $q$
	SELECT m.k, min((m.v #>> '{}')::float4) FROM t_cast_10f f CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10) GROUP BY 1
$q$, '22003');
SELECT * FROM pg_temp.check_10f_err('N8_float8_filter_int4_22P02', $q$
	SELECT m.k, count(*) FILTER (WHERE (m.v #>> '{}')::int4 >= 6) FROM t_cast_10f f CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10) GROUP BY 1
$q$, '22P02');
SELECT * FROM pg_temp.check_10f_err('N8_int8_cast_int2_22003', $q$
	SELECT m.k, sum((m.v #>> '{}')::int2) FROM t_int_cast_10f f CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10) GROUP BY 1
$q$, '22003');
SELECT * FROM pg_temp.check_10f('P6_int8_lossless_casts_stored', 't_int_cast_10f_sift', $q$
	SELECT m.k, sum((m.v #>> '{}')::int8), sum((m.v #>> '{}')::numeric), count(*)
	FROM t_int_cast_10f f CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1 ORDER BY 1
$q$, 'stored');

-- Neon Finding 2: LEFT JOIN to VALUES or MATERIALIZED VALUES CTE periods must fall back cleanly with exact PG parity
SELECT * FROM pg_temp.check_10f('N9_left_join_values_periods_fallback', 't_facts_10f_sift', $q$
	WITH periods(period, rng) AS (
		VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]'))
	)
	SELECT p.period, m.k, count(*), round(avg((m.v #>> '{}')::float8)::numeric, 6)
	FROM t_facts_10f f
	LEFT JOIN periods p ON f.event_date <@ p.rng
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1, 2 ORDER BY 1 NULLS LAST, 2
$q$, 'fallback');

SELECT * FROM pg_temp.check_10f('N9_left_join_mat_values_cte_fallback', 't_facts_10f_sift', $q$
	WITH periods AS MATERIALIZED (
		VALUES ('cur', daterange('2025-07-01', '2025-12-31', '[]'))
	)
	SELECT p.column1, m.k, count(*), round(avg((m.v #>> '{}')::float8)::numeric, 6)
	FROM t_facts_10f f
	LEFT JOIN periods p ON f.event_date <@ p.column2
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_10f WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1, 2 ORDER BY 1 NULLS LAST, 2
$q$, 'fallback');

-- =========================================================================
-- Section D: fix-10g-scope-polish (Item 1: plan-time refusal, Item 2: p.iv, Item 3: ent_month presence + REPEATABLE READ)
-- =========================================================================
CREATE TABLE t_gm_pol_10f (
	group_id int NOT NULL,
	entity_id int NOT NULL,
	deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX t_gm_pol_10f_active ON t_gm_pol_10f (entity_id, group_id) WHERE deleted_at IS NULL;
CREATE INDEX t_gm_pol_10f_journal ON t_gm_pol_10f USING sift_col (entity_id, group_id)
	WITH (track_changes = 'ctid') WHERE deleted_at IS NULL;
INSERT INTO t_gm_pol_10f VALUES (10, 1, NULL), (10, 2, NULL), (10, 3, NULL), (20, 4, NULL);

CREATE TABLE t_pol_10f (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	deleted_at timestamp,
	metrics jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO t_pol_10f
SELECT g, 1 + ((g - 1) % 3), DATE '2024-01-01' + ((g * 5) % 730), NULL,
       CASE WHEN g % 7 = 0 THEN jsonb_build_object('a_overall', 6.0 + (g % 4), 'b_1', 5.0 + (g % 5))
            ELSE jsonb_build_object('a_overall', 6.0 + (g % 4), 'b_1', 5.0 + (g % 5), 'b_2', 7.0 + (g % 3)) END
FROM generate_series(1, 10000) g;
VACUUM (FREEZE, ANALYZE) t_gm_pol_10f, t_pol_10f;

CREATE INDEX t_pol_10f_sift ON t_pol_10f USING sift_col (id, entity_id, event_date, deleted_at, metrics)
WITH (
	key_order = 'entity_id, event_date',
	paths = 'metrics.* float8',
	buckets = 'metrics.*: [6.0, 8.0]',
	track_changes = 'ctid',
	scope = 'group_id: entity_id -> t_gm_pol_10f(entity_id, group_id) using t_gm_pol_10f_active max_multiplicity(3)'
);

-- Item 1: non-whole-month CASE + multi-slot map_each + COUNT(DISTINCT entity_id) uses Stored summary with day masks and keeps exact parity
DO $$
DECLARE p text; plan text := ''; a text; b text; q text; f2 bool;
BEGIN
	SELECT format_major = 2 INTO f2 FROM sift.status('t_pol_10f_sift') LIMIT 1;
	q := $q$
		SELECT split_part(m.k, '_', 1) AS cat,
		       CASE WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-19' THEN 'q1_part'
		            ELSE 'rest' END AS p,
		       round(avg((m.v #>> '{}')::float8)::numeric, 6),
		       count(DISTINCT f.entity_id)
		FROM t_pol_10f f
		CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
		WHERE f.deleted_at IS NULL
		  AND f.entity_id IN (SELECT entity_id FROM t_gm_pol_10f WHERE deleted_at IS NULL AND group_id = 10)
		  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30'
		GROUP BY 1, 2 ORDER BY 1, 2
	$q$;
	SET LOCAL sift.enable_agg = on;
	FOR p IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		plan := plan || p || E'\n';
	END LOOP;
	IF f2 AND plan NOT LIKE '%Scope Source: Stored summary%' THEN
		RAISE EXCEPTION 'Item 1 expected Stored summary, got: %', plan;
	END IF;
	EXECUTE 'SELECT string_agg(x::text, ''|'' ORDER BY x::text) FROM (' || q || ') x' INTO a;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT string_agg(x::text, ''|'' ORDER BY x::text) FROM (' || q || ') x' INTO b;
	IF a IS DISTINCT FROM b THEN
		RAISE EXCEPTION 'Item 1 parity mismatch: % vs %', a, b;
	END IF;
	RAISE NOTICE 'Item1_non_whole_month_case_map_dist_ent_stored: ok';
END $$;

-- Item 1 positive control: single d1m slot with non-whole-month CASE still uses Stored summary
SELECT * FROM pg_temp.check_10f('Item1_single_d1m_non_whole_month_stored', 't_pol_10f_sift', $q$
	SELECT m.k,
	       CASE WHEN f.event_date >= '2025-01-01' AND f.event_date <= '2025-03-19' THEN 'q1_part'
	            ELSE 'rest' END AS p,
	       round(avg((m.v #>> '{}')::float8)::numeric, 6),
	       count(DISTINCT f.entity_id)
	FROM t_pol_10f f
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL AND m.k = 'a_overall'
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_pol_10f WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-06-30'
	GROUP BY 1, 2 ORDER BY 1, 2
$q$, 'stored');

-- Item 2: map_each + per=month/quarter/year + periods p.iv + COUNT(DISTINCT entity_id)
SELECT * FROM pg_temp.check_10f('Item2_map_each_per_month_yoy', 't_pol_10f_sift', $q$
	WITH periods AS (
		SELECT * FROM (VALUES
			('cur',  daterange('2025-01-01', '2025-12-31', '[]'), interval '0 day'),
			('prev', daterange('2024-01-01', '2024-12-31', '[]'), interval '1 year')
		) p(period, rng, iv)
	)
	SELECT split_part(m.k, '_', 1) AS cat, p.period,
	       CAST((CAST(date_trunc('month', f.event_date) AS date) + p.iv) AS date) AS bdate,
	       round(avg((m.v #>> '{}')::float8)::numeric, 6),
	       count(DISTINCT f.entity_id)
	FROM t_pol_10f f
	JOIN periods p ON f.event_date <@ p.rng
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_pol_10f WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2, 3 ORDER BY 1, 2, 3
$q$, 'stored');

SELECT * FROM pg_temp.check_10f('Item2_map_each_per_quarter_yoy', 't_pol_10f_sift', $q$
	WITH periods AS (
		SELECT * FROM (VALUES
			('cur',  daterange('2025-01-01', '2025-12-31', '[]'), interval '0 day'),
			('prev', daterange('2024-01-01', '2024-12-31', '[]'), interval '1 year')
		) p(period, rng, iv)
	)
	SELECT split_part(m.k, '_', 1) AS cat, p.period,
	       CAST((CAST(date_trunc('quarter', f.event_date) AS date) + p.iv) AS date) AS bdate,
	       round(avg((m.v #>> '{}')::float8)::numeric, 6),
	       count(DISTINCT f.entity_id)
	FROM t_pol_10f f
	JOIN periods p ON f.event_date <@ p.rng
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_pol_10f WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2, 3 ORDER BY 1, 2, 3
$q$, 'stored');

SELECT * FROM pg_temp.check_10f('Item2_map_each_per_year_yoy', 't_pol_10f_sift', $q$
	WITH periods AS (
		SELECT * FROM (VALUES
			('cur',  daterange('2025-01-01', '2025-12-31', '[]'), interval '0 day'),
			('prev', daterange('2024-01-01', '2024-12-31', '[]'), interval '1 year')
		) p(period, rng, iv)
	)
	SELECT split_part(m.k, '_', 1) AS cat, p.period,
	       CAST((CAST(date_trunc('year', f.event_date) AS date) + p.iv) AS date) AS bdate,
	       round(avg((m.v #>> '{}')::float8)::numeric, 6),
	       count(DISTINCT f.entity_id)
	FROM t_pol_10f f
	JOIN periods p ON f.event_date <@ p.rng
	CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_pol_10f WHERE deleted_at IS NULL AND group_id = 10)
	GROUP BY 1, 2, 3 ORDER BY 1, 2, 3
$q$, 'stored');

-- Item 3: REPEATABLE READ snapshot isolation with concurrent DML overlay on map_each + dist_ent
BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT count(DISTINCT f.entity_id) AS rr_before
FROM t_pol_10f f CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
WHERE f.deleted_at IS NULL AND m.k LIKE 'b_%'
  AND f.entity_id IN (SELECT entity_id FROM t_gm_pol_10f WHERE deleted_at IS NULL AND group_id = 10);
INSERT INTO t_pol_10f VALUES (99901, 4, DATE '2025-06-01', NULL, '{"a_overall": 9.0, "b_1": 9.0, "b_2": 9.0}'::jsonb);
INSERT INTO t_gm_pol_10f VALUES (10, 4, NULL);
SELECT * FROM pg_temp.check_10f('Item3_rr_after_own_dml', 't_pol_10f_sift', $q$
	SELECT split_part(m.k, '_', 1) AS cat,
	       round(avg((m.v #>> '{}')::float8)::numeric, 6),
	       count(DISTINCT f.entity_id)
	FROM t_pol_10f f CROSS JOIN LATERAL jsonb_each(f.metrics) m(k, v)
	WHERE f.deleted_at IS NULL
	  AND f.entity_id IN (SELECT entity_id FROM t_gm_pol_10f WHERE deleted_at IS NULL AND group_id = 10)
	  AND f.event_date >= '2025-01-01' AND f.event_date <= '2025-12-31'
	GROUP BY 1 ORDER BY 1
$q$, 'fallback');
COMMIT;

DROP TABLE t_pol_10f, t_gm_pol_10f, t_int_cast_10f, t_cast_10f, t_empty_key_10f, t_n2_10f, t_n3_10f, t_merge_10f, t_wide_10f, t_facts_10f, t_gm_10f CASCADE;
RESET TimeZone;
