-- Scope Summary Wave 8B:
--   1a. 4-dim sift_scope + partial-month 2-period rolling window (Nov 15..Dec 15)
--       + jsonb_each(metrics) + LEFT JOIN metric_map + count(DISTINCT member_id)
--       -> Stored summary, raw=0, fb='', 0/0 parity.
--   1b. 4-dim sift_scope + partial-month 62d window (Oct 15..Dec 15, whole
--       interior month Nov) + GROUP BY date_trunc('month', dt) + jsonb_each +
--       LEFT JOIN metric_map + count(DISTINCT member_id) -> Stored summary.
--   2.  Filtered MATERIALIZED member CTE over partial-month 2-period rolling
--       window -> Stored summary, raw=0, fb='', 0/0 parity.
--   3a/3b. 4-dim sift_scope (dims = 'dim1, dim2, dim3, code', wide_dict code
--       with prod(dim1, code) > 128) + CASE WHEN f.code IN (SELECT code FROM
--       ref_codes) ... + jsonb_each + LEFT JOIN metric_map + count(DISTINCT
--       member_id) -> Sift Scope Summary, Stored summary, 0/0 parity.
\pset format unaligned
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';

CREATE TABLE ref_codes (
    code char(2) PRIMARY KEY
);

CREATE TABLE members (
    id int PRIMARY KEY,
    attr text NOT NULL
);

CREATE TABLE pairs (
    member_id int NOT NULL,
    group_id int NOT NULL
);
CREATE UNIQUE INDEX pairs_group_member_idx ON pairs (group_id, member_id);

CREATE TABLE metric_map (
    dim1 int NOT NULL,
    k text NOT NULL,
    grp text NOT NULL,
    sub text,
    PRIMARY KEY (dim1, k)
);

CREATE TABLE facts (
    id int PRIMARY KEY,
    member_id int NOT NULL,
    dt date NOT NULL,
    dim1 int NOT NULL,
    dim2 text NOT NULL,
    dim3 text NOT NULL,
    code varchar(4),
    metrics jsonb NOT NULL,
    deleted_at timestamp
);

INSERT INTO ref_codes (code) VALUES ('AA'), ('BB');

INSERT INTO members (id, attr)
SELECT g, CASE WHEN g % 3 = 0 THEN 'A' ELSE 'B' END
FROM generate_series(1, 60) g;

INSERT INTO pairs (member_id, group_id)
SELECT g, 1 FROM generate_series(1, 60) g;

INSERT INTO metric_map (dim1, k, grp, sub) VALUES
    (1, 'k1', 'M1', 'S1'),
    (1, 'k2', 'M2', NULL),
    (2, 'k1', 'M1', 'S2'),
    (2, 'k2', 'M2', NULL),
    (3, 'k1', 'M1', 'S1'),
    (3, 'k2', 'M3', NULL);

-- 18,000 rows across 60 members over Oct..Dec 2025 & Oct..Dec 2026
-- (50 rows/member/month >= em_min_rows=20 so entity_month is built).
-- dim1 has 10 values and code has 40 values (wide_dict, prod=400 > 128).
INSERT INTO facts (id, member_id, dt, dim1, dim2, dim3, code, metrics, deleted_at)
SELECT
    g,
    1 + ((g - 1) % 60),
    CASE
        WHEN g <= 9000 THEN DATE '2026-10-01' + (g % 92)
        ELSE DATE '2025-10-01' + (g % 92)
    END,
    1 + ((g / 2) % 10),
    'D' || (1 + ((g / 3) % 4)),
    CASE WHEN g % 3 = 0 THEN 'X' WHEN g % 3 = 1 THEN 'Y' ELSE 'Z' END,
    CASE
        WHEN g % 41 = 0 THEN NULL
        WHEN g % 41 = 1 THEN 'AA'
        WHEN g % 41 = 2 THEN 'BB'
        ELSE 'C' || lpad(((g % 38) + 1)::text, 2, '0')
    END,
    CASE
        WHEN g % 4 = 0 THEN jsonb_build_object(
            'k1', round((4.0 + (g % 60) / 10.0)::numeric, 1)
        )
        ELSE jsonb_build_object(
            'k1', round((4.0 + (g % 60) / 10.0)::numeric, 1),
            'k2', round((5.0 + ((g * 3) % 50) / 10.0)::numeric, 1)
        )
    END,
    CASE WHEN g % 37 = 0 THEN TIMESTAMP '2026-12-20 00:00:00' ELSE NULL END
FROM generate_series(1, 18000) g;

VACUUM (FREEZE, ANALYZE) ref_codes, members, pairs, metric_map, facts;

CREATE INDEX facts_col ON facts
    USING sift_col (id, member_id, dt, dim1, dim2, dim3, code, metrics, deleted_at)
    WITH (
        key_order = 'member_id, dt',
        paths = 'metrics.* float8',
        preagg = basic
    );

CREATE INDEX facts_scope_grp ON facts
    USING sift_scope (member_id, dt)
    WITH (
        base = facts_col,
        pairs = 'pairs(member_id, group_id) using pairs_group_member_idx',
        dims = 'dim1, dim2, dim3, code',
        measures = 'metrics.*: [6.0, 8.0]'
    )
    WHERE deleted_at IS NULL;

ANALYZE ref_codes, members, pairs, metric_map, facts;

SELECT entity_month_raw_bytes > 0 AS has_entity_month
FROM sift.scope_section_sizes('facts_scope_grp');

CREATE FUNCTION pg_temp.check_stored(q text, require_stored boolean)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    p jsonb;
    d1 int;
    d2 int;
    n_summary int;
    stored int;
    raw int;
    src text;
    fb text;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE _want AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE _got AS ' || q INTO j;

    SELECT count(*) INTO d1 FROM (TABLE _want EXCEPT ALL TABLE _got) x;
    SELECT count(*) INTO d2 FROM (TABLE _got EXCEPT ALL TABLE _want) x;
    DROP TABLE _want, _got;

    p := j #> '{0,Plan}';
    n_summary := coalesce((SELECT count(*) FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")') x), 0);
    stored := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Stored Summaries Read"') x), 0);
    raw := coalesce((SELECT sum(x::int) FROM jsonb_path_query(p, 'strict $.** ? (@."Actual Loops" > 0)."Sift"."Granules"."Scanned"') x), 0);
    src := coalesce((SELECT string_agg(x #>> '{}', ',') FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")."Scope Source"') x), '');
    fb := coalesce((SELECT string_agg(x #>> '{}', ',') FROM jsonb_path_query(p, 'strict $.** ? (@."Custom Plan Provider" == "Sift Scope Summary")."Scope Fallback"') x), '');

    IF d1 <> 0 OR d2 <> 0 THEN
        RETURN format('DIFF=%s/%s', d1, d2);
    END IF;
    IF n_summary = 0 THEN
        RETURN format('NO_SUMMARY summary=%s raw=%s src=%s fb=%s', n_summary, raw, src, fb);
    END IF;
    IF require_stored AND (stored = 0 OR raw > 0 OR src NOT LIKE '%Stored summary%' OR fb <> '') THEN
        RETURN format('NO_STORED summary=%s stored=%s raw=%s src=%s fb=%s', n_summary, stored, raw, src, fb);
    END IF;
    RETURN 'ok';
END $$;

-- Case 1a: 4-dim sift_scope + partial-month 2-period rolling window (Nov 15..Dec 15)
-- + jsonb_each(metrics) + LEFT JOIN metric_map + count(DISTINCT member_id).
SELECT pg_temp.check_stored($q$
WITH f_rows AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.metrics,
           CAST('cur' AS text) AS period
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2026-11-15' AND f.dt <= DATE '2026-12-15'
      AND f.member_id IN (SELECT p.member_id FROM pairs p WHERE p.group_id IN (1))
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.metrics,
           CAST('prev' AS text) AS period
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-11-15' AND f.dt <= DATE '2025-12-15'
      AND f.member_id IN (SELECT p.member_id FROM pairs p WHERE p.group_id IN (1))
),
parsed AS (
    SELECT r.id, r.member_id, r.period,
           coalesce(mm.grp, split_part(kv.key, '_', 1)) AS grp,
           CASE WHEN mm.grp IS NOT NULL THEN nullif(mm.sub, '') ELSE nullif(split_part(kv.key, '_', 2), '') END AS sub,
           CAST((kv.value #>> '{}') AS float8) AS val
    FROM f_rows r
    CROSS JOIN LATERAL jsonb_each(r.metrics) AS kv(key, value)
    LEFT JOIN metric_map mm ON mm.dim1 = r.dim1 AND mm.k = kv.key
)
SELECT grp, sub, period,
       round(avg(val)::numeric, 6) AS avg_val,
       count(DISTINCT id) AS cnt_id,
       count(DISTINCT member_id) AS cnt_m,
       count(DISTINCT id) FILTER (WHERE val >= 8.0) AS hi_cnt
FROM parsed
GROUP BY grp, sub, period
ORDER BY grp, sub, period
$q$, true) AS case1a_partial_2p_dim_stored;

-- Case 1b: Partial-month 62d window (Oct 15..Dec 15, whole interior month Nov)
-- + GROUP BY date_trunc('month', dt) + jsonb_each + LEFT JOIN metric_map
-- + count(DISTINCT member_id).
SELECT pg_temp.check_stored($q$
SELECT date_trunc('month', f.dt) AS bdt,
       coalesce(mm.grp, split_part(kv.key, '_', 1)) AS grp,
       CASE WHEN mm.grp IS NOT NULL THEN nullif(mm.sub, '') ELSE nullif(split_part(kv.key, '_', 2), '') END AS sub,
       round(avg((kv.value #>> '{}')::float8)::numeric, 6) AS avg_val,
       count(DISTINCT f.id) AS cnt_id,
       count(DISTINCT f.member_id) AS cnt_m
FROM facts f
CROSS JOIN LATERAL jsonb_each(f.metrics) AS kv(key, value)
LEFT JOIN metric_map mm ON mm.dim1 = f.dim1 AND mm.k = kv.key
WHERE f.deleted_at IS NULL
  AND f.dt >= DATE '2026-10-15' AND f.dt <= DATE '2026-12-15'
  AND f.member_id IN (SELECT p.member_id FROM pairs p WHERE p.group_id = 1)
GROUP BY 1, 2, 3
ORDER BY 1, 2, 3
$q$, true) AS case1b_partial_by_month_interior_stored;

-- Case 2: Same over a filtered MATERIALIZED member CTE.
SELECT pg_temp.check_stored($q$
WITH tm AS MATERIALIZED (
    SELECT m.* FROM members m
    WHERE m.id IN (SELECT p.member_id FROM pairs p WHERE p.group_id IN (1))
      AND m.attr = 'A'
),
f_rows AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.metrics,
           CAST('cur' AS text) AS period
    FROM facts f
    INNER JOIN tm ON tm.id = f.member_id
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2026-11-15' AND f.dt <= DATE '2026-12-15'
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.metrics,
           CAST('prev' AS text) AS period
    FROM facts f
    INNER JOIN tm ON tm.id = f.member_id
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-11-15' AND f.dt <= DATE '2025-12-15'
),
parsed AS (
    SELECT r.id, r.member_id, r.period,
           coalesce(mm.grp, split_part(kv.key, '_', 1)) AS grp,
           CASE WHEN mm.grp IS NOT NULL THEN nullif(mm.sub, '') ELSE nullif(split_part(kv.key, '_', 2), '') END AS sub,
           CAST((kv.value #>> '{}') AS float8) AS val
    FROM f_rows r
    CROSS JOIN LATERAL jsonb_each(r.metrics) AS kv(key, value)
    LEFT JOIN metric_map mm ON mm.dim1 = r.dim1 AND mm.k = kv.key
)
SELECT grp, sub, period,
       round(avg(val)::numeric, 6) AS avg_val,
       count(DISTINCT id) AS cnt_id,
       count(DISTINCT member_id) AS cnt_m,
       count(DISTINCT id) FILTER (WHERE val >= 8.0) AS hi_cnt
FROM parsed
GROUP BY grp, sub, period
ORDER BY grp, sub, period
$q$, true) AS case2_partial_mat_cte_dim_stored;

-- Case 3a: 4-dim sift_scope (dims = 'dim1, dim2, dim3, code', wide_dict code)
-- + CASE WHEN f.code IN (SELECT code FROM ref_codes) ... + jsonb_each(metrics)
-- + LEFT JOIN metric_map + count(DISTINCT member_id).
SELECT pg_temp.check_stored($q$
WITH f_rows AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.metrics,
           CAST('cur' AS text) AS period,
           CASE WHEN f.code IN (SELECT code FROM ref_codes)
                THEN jsonb_build_object('code', f.code, 'type', 'c')
                ELSE NULL END AS dim
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2026-11-15' AND f.dt <= DATE '2026-12-15'
      AND f.member_id IN (SELECT p.member_id FROM pairs p WHERE p.group_id IN (1))
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.metrics,
           CAST('prev' AS text) AS period,
           CASE WHEN f.code IN (SELECT code FROM ref_codes)
                THEN jsonb_build_object('code', f.code, 'type', 'c')
                ELSE NULL END AS dim
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-11-15' AND f.dt <= DATE '2025-12-15'
      AND f.member_id IN (SELECT p.member_id FROM pairs p WHERE p.group_id IN (1))
),
parsed AS (
    SELECT r.id, r.member_id, r.period, r.dim,
           coalesce(mm.grp, split_part(kv.key, '_', 1)) AS grp,
           CASE WHEN mm.grp IS NOT NULL THEN nullif(mm.sub, '') ELSE nullif(split_part(kv.key, '_', 2), '') END AS sub,
           CAST((kv.value #>> '{}') AS float8) AS val
    FROM f_rows r
    CROSS JOIN LATERAL jsonb_each(r.metrics) AS kv(key, value)
    LEFT JOIN metric_map mm ON mm.dim1 = r.dim1 AND mm.k = kv.key
)
SELECT grp, sub, period, dim,
       round(avg(val)::numeric, 6) AS avg_val,
       count(DISTINCT id) AS cnt_id,
       count(DISTINCT member_id) AS cnt_m
FROM parsed
GROUP BY grp, sub, period, dim
ORDER BY grp, sub, period, dim
$q$, true) AS case3a_4dim_code_subplan_group;

-- Case 3b: Same 4-dim code subplan over a filtered MATERIALIZED member CTE.
SELECT pg_temp.check_stored($q$
WITH tm AS MATERIALIZED (
    SELECT m.* FROM members m
    WHERE m.id IN (SELECT p.member_id FROM pairs p WHERE p.group_id IN (1))
      AND m.attr = 'A'
),
f_rows AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.metrics,
           CAST('cur' AS text) AS period,
           CASE WHEN f.code IN (SELECT code FROM ref_codes)
                THEN jsonb_build_object('code', f.code, 'type', 'c')
                ELSE NULL END AS dim
    FROM facts f
    INNER JOIN tm ON tm.id = f.member_id
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2026-11-15' AND f.dt <= DATE '2026-12-15'
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.metrics,
           CAST('prev' AS text) AS period,
           CASE WHEN f.code IN (SELECT code FROM ref_codes)
                THEN jsonb_build_object('code', f.code, 'type', 'c')
                ELSE NULL END AS dim
    FROM facts f
    INNER JOIN tm ON tm.id = f.member_id
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-11-15' AND f.dt <= DATE '2025-12-15'
),
parsed AS (
    SELECT r.id, r.member_id, r.period, r.dim,
           coalesce(mm.grp, split_part(kv.key, '_', 1)) AS grp,
           CASE WHEN mm.grp IS NOT NULL THEN nullif(mm.sub, '') ELSE nullif(split_part(kv.key, '_', 2), '') END AS sub,
           CAST((kv.value #>> '{}') AS float8) AS val
    FROM f_rows r
    CROSS JOIN LATERAL jsonb_each(r.metrics) AS kv(key, value)
    LEFT JOIN metric_map mm ON mm.dim1 = r.dim1 AND mm.k = kv.key
)
SELECT grp, sub, period, dim,
       round(avg(val)::numeric, 6) AS avg_val,
       count(DISTINCT id) AS cnt_id,
       count(DISTINCT member_id) AS cnt_m
FROM parsed
GROUP BY grp, sub, period, dim
ORDER BY grp, sub, period, dim
$q$, true) AS case3b_4dim_code_subplan_panel;

DROP TABLE facts, metric_map, pairs, members, ref_codes;
DROP EXTENSION pg_sift;
