-- Analytics Track 5C: high-card HT presizing, gid_fold stack-HT bypass, jsonb double-copy bypass,
-- vectorized COALESCE fast path (with short-circuit raising parity), jexpr_row batching, and low-work_mem spill parity.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;
SET sift.agg_force = on;

CREATE TABLE t5c_periods (
	id int4 PRIMARY KEY,
	bucket text NOT NULL
);
CREATE TABLE t5c_entities (
	id int4 PRIMARY KEY,
	tenant_id int4 NOT NULL,
	tier text NOT NULL
);
CREATE TABLE t5c_entity_clusters (
	entity_id int4 NOT NULL,
	cluster_id int4 NOT NULL,
	PRIMARY KEY (cluster_id, entity_id)
);
CREATE TABLE t5c_label_maps (
	tenant_id int4 NOT NULL,
	scope text NOT NULL,
	raw_label text NOT NULL,
	mapped_label text NOT NULL,
	weight float8 NOT NULL
);
CREATE UNIQUE INDEX t5c_label_maps_lookup_idx
	ON t5c_label_maps (tenant_id, scope, raw_label) INCLUDE (mapped_label, weight);

CREATE TABLE t5c_facts (
	id int4 NOT NULL,
	period_id int4 NOT NULL,
	entity_id int4 NOT NULL,
	zero_col int4 NOT NULL,
	meta jsonb NOT NULL,
	meta_hi jsonb NOT NULL,
	items jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO t5c_periods
SELECT g, 'p_' || g FROM generate_series(1, 34) g;

INSERT INTO t5c_entities
SELECT g, (g % 5) + 1, 'tier_' || (g % 3) FROM generate_series(1, 200) g;

INSERT INTO t5c_entity_clusters
SELECT g, CASE WHEN g <= 120 THEN 1 ELSE 2 END FROM generate_series(1, 200) g;

INSERT INTO t5c_label_maps
SELECT t, 's_' || s, 'lbl_' || l, 'mapped_' || (l % 40), (l % 11)::float8
FROM generate_series(1, 5) t,
     generate_series(1, 4) s,
     generate_series(1, 250) l;

INSERT INTO t5c_facts
SELECT
	g,
	((g - 1) % 34) + 1,
	((g - 1) % 200) + 1,
	0,
	jsonb_build_object('k', g % 250, 't', g % 7),
	jsonb_build_object('hi', g, 'pad', repeat('x', 24), 't', g % 7),
	jsonb_build_array(
		jsonb_build_object('scope', 's_' || ((g % 4) + 1), 'raw_label', 'lbl_' || ((g % 300) + 1), 'score', (g % 10)::numeric),
		jsonb_build_object('scope', 's_' || (((g + 1) % 4) + 1), 'raw_label', 'lbl_' || (((g * 7) % 300) + 1), 'score', ((g + 3) % 10)::numeric)
	)
FROM generate_series(1, 5000) g;

CREATE INDEX t5c_facts_col ON t5c_facts
	USING sift_col (id, period_id, entity_id, zero_col, meta, meta_hi, items)
	WITH (paths = 'meta.k int4, meta_hi.hi int4, items[]{scope text, raw_label text, score float8}');

VACUUM ANALYZE t5c_periods, t5c_entities, t5c_entity_clusters, t5c_label_maps, t5c_facts;

CREATE FUNCTION t5c_parity(label text, q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	diff_rows bigint;
	got_rows bigint;
	used_sift bool := false;
	l text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		used_sift := used_sift OR l ~ 'Custom Scan \(Sift (Two-Level )?Aggregate\)';
	END LOOP;
	DROP TABLE IF EXISTS _t5c_pg;
	DROP TABLE IF EXISTS _t5c_sift;
	EXECUTE 'CREATE TEMP TABLE _t5c_sift AS ' || q;
	SELECT count(*) INTO got_rows FROM _t5c_sift;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'CREATE TEMP TABLE _t5c_pg AS ' || q;
	PERFORM set_config('sift.enable_agg', 'on', true);
	SELECT count(*) INTO diff_rows FROM (
		(TABLE _t5c_pg EXCEPT ALL TABLE _t5c_sift)
		UNION ALL
		(TABLE _t5c_sift EXCEPT ALL TABLE _t5c_pg)
	) d;
	DROP TABLE _t5c_pg, _t5c_sift;
	RETURN format('%s | sift=%s | rows=%s | diff=%s', label, used_sift, got_rows, diff_rows);
END $$;

CREATE FUNCTION t5c_err_parity(label text, q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	pg_state text := 'OK';
	sift_state text := 'OK';
	used_sift bool := false;
	l text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		used_sift := used_sift OR l ~ 'Custom Scan \(Sift (Two-Level )?Aggregate\)';
	END LOOP;
	BEGIN
		EXECUTE q;
	EXCEPTION WHEN OTHERS THEN
		sift_state := SQLSTATE;
	END;
	PERFORM set_config('sift.enable_agg', 'off', true);
	BEGIN
		EXECUTE q;
	EXCEPTION WHEN OTHERS THEN
		pg_state := SQLSTATE;
	END;
	PERFORM set_config('sift.enable_agg', 'on', true);
	RETURN format('%s | sift=%s | pg=%s | sift_st=%s | same=%s', label, used_sift, pg_state, sift_state, pg_state = sift_state);
END $$;

-- 1. Section 0 + Rank #4 2-arm high-card star + lateral jsonb_array_elements + COALESCE + high-card jsonb
SELECT t5c_parity('2arm_highcard_jsonb_coalesce', $q$
	WITH arm1 AS (
		SELECT f.id, f.period_id,
		       jsonb_build_object('k', f.id % 250, 't', f.period_id % 7) AS meta,
		       jsonb_build_object('hi', f.id, 'pad', repeat('x', 24)) AS meta_hi,
		       en.tenant_id,
		       e->>'scope' AS scope, e->>'raw_label' AS raw_label,
		       COALESCE(lm.mapped_label, e->>'raw_label') AS final_label,
		       count(*) AS cnt, sum((e->>'score')::float8) AS tot
		FROM t5c_facts f
		JOIN t5c_periods p ON p.id = f.period_id
		JOIN t5c_entities en ON en.id = f.entity_id
		JOIN t5c_entity_clusters ec ON ec.entity_id = en.id AND ec.cluster_id = 1
		CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
		LEFT JOIN LATERAL (
			SELECT m.mapped_label
			FROM t5c_label_maps m
			WHERE m.tenant_id = en.tenant_id
			  AND m.scope = e->>'scope'
			  AND m.raw_label = e->>'raw_label'
			LIMIT 1
		) lm ON true
		WHERE f.period_id BETWEEN 1 AND 20
		GROUP BY 1, 2, 3, 4, 5, 6, 7, 8
	),
	arm2 AS (
		SELECT f.id, f.period_id,
		       jsonb_build_object('k', f.id % 250, 't', f.period_id % 7) AS meta,
		       jsonb_build_object('hi', f.id, 'pad', repeat('x', 24)) AS meta_hi,
		       en.tenant_id,
		       e->>'scope' AS scope, e->>'raw_label' AS raw_label,
		       COALESCE(lm.mapped_label, 'fallback') AS final_label,
		       count(*) AS cnt, avg((e->>'score')::float8) AS avg_score
		FROM t5c_facts f
		JOIN t5c_periods p ON p.id = f.period_id
		JOIN t5c_entities en ON en.id = f.entity_id
		JOIN t5c_entity_clusters ec ON ec.entity_id = en.id AND ec.cluster_id = 1
		CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
		LEFT JOIN LATERAL (
			SELECT m.mapped_label
			FROM t5c_label_maps m
			WHERE m.tenant_id = en.tenant_id
			  AND m.scope = e->>'scope'
			  AND m.raw_label = e->>'raw_label'
			LIMIT 1
		) lm ON true
		WHERE f.period_id BETWEEN 1 AND 20
		GROUP BY 1, 2, 3, 4, 5, 6, 7, 8
	)
	SELECT 'arm1' AS arm, id, period_id, meta, meta_hi, tenant_id, scope, raw_label, final_label, cnt, round(tot::numeric, 6) AS metric FROM arm1
	UNION ALL
	SELECT 'arm2' AS arm, id, period_id, meta, meta_hi, tenant_id, scope, raw_label, final_label, cnt, round(avg_score::numeric, 6) AS metric FROM arm2
$q$);

-- 2. Short-circuit COALESCE raising parity: arg 1 non-NULL must NOT evaluate 1/0; NULL arg 1 MUST raise
SELECT t5c_err_parity('coalesce_shortcircuit_nonnull_jexpr', $q$
	SELECT f.id, COALESCE(e->>'raw_label', (100 / f.zero_col)::text) AS lbl, count(*)
	FROM t5c_facts f
	JOIN t5c_entities en ON en.id = f.entity_id
	CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
	WHERE f.period_id BETWEEN 1 AND 20
	GROUP BY 1, 2
$q$);

SELECT t5c_err_parity('coalesce_shortcircuit_null_raises', $q$
	SELECT f.id, COALESCE(lm.mapped_label, (100 / f.zero_col)::text) AS lbl, count(*)
	FROM t5c_facts f
	JOIN t5c_entities en ON en.id = f.entity_id
	CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
	LEFT JOIN t5c_label_maps lm ON lm.tenant_id = en.tenant_id AND lm.scope = e->>'scope' AND lm.raw_label = e->>'raw_label'
	WHERE f.period_id BETWEEN 1 AND 20
	GROUP BY 1, 2
$q$);

SELECT t5c_err_parity('coalesce_shortcircuit_int_nonnull_scan', $q$
	SELECT COALESCE(f.zero_col, 100 / f.zero_col) AS v, count(*)
	FROM t5c_facts f
	WHERE f.period_id BETWEEN 1 AND 20
	GROUP BY 1
$q$);

SELECT t5c_err_parity('coalesce_shortcircuit_int_null_scan_raises', $q$
	SELECT COALESCE(NULLIF(f.zero_col, 0), 100 / f.zero_col) AS v, count(*)
	FROM t5c_facts f
	WHERE f.period_id BETWEEN 1 AND 20
	GROUP BY 1
$q$);

-- 3. Multi-raising jexpr (jexpr_row) parity without 1-row group update thrashing
SELECT t5c_parity('jexpr_row_multi_raising_valid', $q$
	SELECT f.id,
	       (100 / (f.id + en.tenant_id)) AS s1,
	       (100 / (en.tenant_id + COALESCE(lm.weight::int, 1))) AS s2,
	       count(*) AS cnt
	FROM t5c_facts f
	JOIN t5c_entities en ON en.id = f.entity_id
	CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
	LEFT JOIN LATERAL (
		SELECT m.weight
		FROM t5c_label_maps m
		WHERE m.tenant_id = en.tenant_id
		  AND m.scope = e->>'scope'
		  AND m.raw_label = e->>'raw_label'
		LIMIT 1
	) lm ON true
	WHERE f.period_id BETWEEN 1 AND 20
	GROUP BY 1, 2, 3
$q$);

SELECT t5c_err_parity('jexpr_row_multi_raising_error', $q$
	SELECT f.id,
	       (100 / NULLIF(f.zero_col, 1)) AS r1,
	       (100 / NULLIF(en.tenant_id, 1)) AS r2,
	       count(*)
	FROM t5c_facts f
	JOIN t5c_entities en ON en.id = f.entity_id
	CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
	WHERE f.period_id BETWEEN 1 AND 5
	GROUP BY 1, 2, 3
$q$);

-- 4. Grouping sets mixing high-card and low-card sets (AggSet-local gid_fold + presizing)
SELECT t5c_parity('grouping_sets_mixed_card', $q$
	SELECT f.id, jsonb_build_object('hi', f.id, 'pad', repeat('x', 24)) AS meta_hi, f.period_id, count(*) AS cnt, sum(f.entity_id) AS s
	FROM t5c_facts f
	WHERE f.period_id BETWEEN 1 AND 20
	GROUP BY GROUPING SETS ((f.id, jsonb_build_object('hi', f.id, 'pad', repeat('x', 24))), (f.period_id), ())
$q$);

-- 5. Low-work_mem spill parity with high-cardinality jsonb keys (triggers raw_bypass + spill reset + rescan)
SET work_mem = '64kB';
SET hash_mem_multiplier = 1;
SELECT t5c_parity('low_work_mem_64kb_jsonb_spill', $q$
	SELECT f.id, jsonb_build_object('hi', f.id, 'pad', repeat('x', 24)) AS meta_hi, e->>'raw_label' AS lbl, count(*) AS cnt
	FROM t5c_facts f
	CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
	GROUP BY 1, 2, 3
$q$);
SELECT count(*) AS tmp_files_after_spill FROM pg_ls_tmpdir();
RESET work_mem;
RESET hash_mem_multiplier;

-- 6. Rescan parity over high-card jsonb (nested loop rescan / prepared plan)
SELECT t5c_parity('rescan_highcard_jsonb', $q$
	SELECT p.id AS pid, s.cnt
	FROM t5c_periods p
	CROSS JOIN LATERAL (
		SELECT count(*) AS cnt
		FROM (
			SELECT f.id, jsonb_build_object('hi', f.id, 'pad', repeat('x', 24)) AS meta_hi
			FROM t5c_facts f
			WHERE f.period_id = p.id
			GROUP BY 1, 2
		) g
	) s
	WHERE p.id <= 5
$q$);

-- 7. Vectorized COALESCE fallback parity on non-native / NaN vectors (sift_agg_coal_derive + jexpr_row)
CREATE TABLE t5c_coal_dims (
	id int4 PRIMARY KEY
);
INSERT INTO t5c_coal_dims SELECT g FROM generate_series(1, 20) g;

CREATE TABLE t5c_coal_facts (
	id int4 NOT NULL,
	dim_id int4 NOT NULL,
	num10 numeric(10,0),
	num10_nan numeric(10,0),
	u uuid,
	iv interval,
	f8 float8,
	items jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO t5c_coal_facts
SELECT
	g,
	((g - 1) % 18) + 1,
	CASE WHEN g % 4 = 0 THEN NULL ELSE g::numeric(10,0) END,
	CASE WHEN g % 6 = 0 THEN NULL WHEN g % 6 = 1 THEN 'NaN'::numeric(10,0) ELSE g::numeric(10,0) END,
	CASE WHEN g % 5 = 0 THEN NULL ELSE ('11111111-1111-1111-1111-' || lpad(g::text, 12, '0'))::uuid END,
	CASE WHEN g % 7 = 0 THEN NULL ELSE (g || ' minutes')::interval END,
	CASE WHEN g % 8 = 0 THEN NULL WHEN g % 8 = 1 THEN 'NaN'::float8 ELSE g::float8 END,
	jsonb_build_array(jsonb_build_object('k', g % 3))
FROM generate_series(1, 120) g;

CREATE INDEX t5c_coal_facts_col ON t5c_coal_facts
	USING sift_col (id, dim_id, num10, num10_nan, u, iv, f8, items)
	WITH (paths = 'items[]{k int4}');
VACUUM ANALYZE t5c_coal_dims, t5c_coal_facts;

SELECT t5c_parity('coal_derive_num10_scan', $q$
	SELECT COALESCE(num10, 999::numeric) AS c, count(*)
	FROM t5c_coal_facts
	GROUP BY 1
$q$);

SELECT t5c_parity('coal_derive_num10_unnest', $q$
	SELECT COALESCE(f.num10, 999::numeric) AS c, count(*)
	FROM t5c_coal_facts f
	CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
	GROUP BY 1
$q$);

SELECT t5c_parity('coal_derive_num10_nan_unnest', $q$
	SELECT COALESCE(f.num10_nan, 999::numeric) AS c, count(*)
	FROM t5c_coal_facts f
	CROSS JOIN LATERAL jsonb_array_elements(f.items) AS e
	GROUP BY 1
$q$);

SELECT t5c_parity('coal_derive_uuid_scan', $q$
	SELECT COALESCE(u, '00000000-0000-0000-0000-000000000000'::uuid) AS c, count(*)
	FROM t5c_coal_facts
	GROUP BY 1
$q$);

SELECT t5c_parity('coal_derive_interval_scan', $q$
	SELECT COALESCE(iv, interval '1 day') AS c, count(*)
	FROM t5c_coal_facts
	GROUP BY 1
$q$);

SELECT t5c_parity('coal_derive_float8_nan_scan', $q$
	SELECT COALESCE(f8, 999.0::float8) AS c, count(*)
	FROM t5c_coal_facts
	GROUP BY 1
$q$);

SELECT t5c_parity('jexpr_row_coal_num10', $q$
	SELECT (100 / (COALESCE(f.id, 1) + d.id)) AS s1,
	       (100 / (d.id + 1)) AS s2,
	       COALESCE(f.num10, 999::numeric) AS c,
	       count(*)
	FROM t5c_coal_facts f
	RIGHT JOIN t5c_coal_dims d ON d.id = f.dim_id
	GROUP BY 1, 2, 3
$q$);

SELECT t5c_parity('jexpr_row_coal_uuid', $q$
	SELECT (100 / (COALESCE(f.id, 1) + d.id)) AS s1,
	       (100 / (d.id + 1)) AS s2,
	       COALESCE(f.u, '00000000-0000-0000-0000-000000000000'::uuid) AS c,
	       count(*)
	FROM t5c_coal_facts f
	RIGHT JOIN t5c_coal_dims d ON d.id = f.dim_id
	GROUP BY 1, 2, 3
$q$);

SELECT t5c_parity('jexpr_row_coal_interval', $q$
	SELECT (100 / (COALESCE(f.id, 1) + d.id)) AS s1,
	       (100 / (d.id + 1)) AS s2,
	       COALESCE(f.iv, interval '1 day') AS c,
	       count(*)
	FROM t5c_coal_facts f
	RIGHT JOIN t5c_coal_dims d ON d.id = f.dim_id
	GROUP BY 1, 2, 3
$q$);

SELECT t5c_parity('jexpr_row_coal_float8_nan', $q$
	SELECT (100 / (COALESCE(f.id, 1) + d.id)) AS s1,
	       (100 / (d.id + 1)) AS s2,
	       COALESCE(f.f8, 999.0::float8) AS c,
	       count(*)
	FROM t5c_coal_facts f
	RIGHT JOIN t5c_coal_dims d ON d.id = f.dim_id
	GROUP BY 1, 2, 3
$q$);

DROP TABLE t5c_coal_facts, t5c_coal_dims;
DROP FUNCTION t5c_parity(text, text);
DROP FUNCTION t5c_err_parity(text, text);
DROP TABLE t5c_facts, t5c_label_maps, t5c_entity_clusters, t5c_entities, t5c_periods;
