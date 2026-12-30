-- Scope Summary Wave 6B:
--   1. Window-bounded month-bucket group estimation in summary_groups() so
--      2-period shifted month-grain queries with jsonb_each + LEFT JOIN lookup
--      do not inflate estimated rows into millions and lose on cost.
--   2. LEFT JOIN LATERAL unnest(tm.tags) ON true on a MATERIALIZED member CTE
--      folded into the member lookup join rel (0/1-element direct summary exec
--      and multi-element safe fallback with exact parity).
--   3. Fact-column varchar IN (SELECT bpchar FROM ref_codes) derived dim with
--      jsonb_each + LEFT JOIN metric_map when the 2-dim rollup is stored.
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
    attr text NOT NULL,
    tags_single text[],
    tags_multi text[]
);

CREATE TABLE pairs (
    member_id int NOT NULL,
    group_id int NOT NULL
);
CREATE UNIQUE INDEX pairs_group_member_idx ON pairs (group_id, member_id);

CREATE TABLE metric_map (
    dim1 int NOT NULL,
    k text NOT NULL,
    mapped_cat text NOT NULL,
    mapped_sub text
);

CREATE TABLE facts (
    id int PRIMARY KEY,
    member_id int NOT NULL,
    dt date NOT NULL,
    dim1 int NOT NULL,
    code varchar(4),
    metrics jsonb NOT NULL,
    deleted_at timestamp
);

INSERT INTO ref_codes (code) VALUES ('AA'), ('BB');

INSERT INTO members (id, attr, tags_single, tags_multi)
SELECT
    g,
    CASE WHEN g % 2 = 0 THEN 'A' ELSE 'B' END,
    CASE
        WHEN g % 5 = 0 THEN NULL
        WHEN g % 5 = 1 THEN '{}'::text[]
        WHEN g % 5 = 2 THEN ARRAY['R1']
        ELSE ARRAY['R2']
    END,
    CASE
        WHEN g % 4 = 0 THEN NULL
        WHEN g % 4 = 1 THEN '{}'::text[]
        WHEN g % 4 = 2 THEN ARRAY['C1']
        ELSE ARRAY['C1', 'C2']
    END
FROM generate_series(1, 60) g;

INSERT INTO pairs (member_id, group_id)
SELECT g, 1 FROM generate_series(1, 40) g
UNION ALL
SELECT g, 2 FROM generate_series(21, 60) g;

INSERT INTO metric_map (dim1, k, mapped_cat, mapped_sub) VALUES
    (1, 'k1', 'M1', 'S1'),
    (1, 'k2', 'M2', NULL),
    (2, 'k1', 'M1', 'S2'),
    (2, 'k2', 'M2', NULL);

INSERT INTO facts (id, member_id, dt, dim1, code, metrics, deleted_at)
SELECT
    g,
    1 + (g % 60),
    CASE
        WHEN g <= 2400 THEN DATE '2026-11-15' + (g % 31)
        ELSE DATE '2025-11-15' + (g % 31)
    END,
    1 + ((g / 2) % 2),
    CASE
        WHEN g % 5 = 0 THEN NULL
        WHEN g % 5 = 1 THEN 'AA'
        WHEN g % 5 = 2 THEN 'BB'
        ELSE 'CC'
    END,
    jsonb_build_object(
        'k1', round((4.0 + (g % 60) / 10.0)::numeric, 1),
        'k2', round((5.0 + ((g * 3) % 50) / 10.0)::numeric, 1)
    ),
    CASE WHEN g % 25 = 0 THEN TIMESTAMP '2026-12-20 00:00:00' ELSE NULL END
FROM generate_series(1, 4800) g;

VACUUM (FREEZE, ANALYZE) ref_codes, members, pairs, metric_map, facts;

CREATE INDEX facts_col ON facts
    USING sift_col (id, member_id, dt, dim1, code, metrics, deleted_at)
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
        dims = 'dim1, code',
        measures = 'metrics.*: [6.0, 8.0]'
    )
    WHERE deleted_at IS NULL;

CREATE OR REPLACE FUNCTION check_scope_unlock(label text, q text) RETURNS text
LANGUAGE plpgsql AS $$
DECLARE
    line text;
    hit boolean := false;
    est_rows numeric := -1;
    m text[];
    diff_cnt bigint;
BEGIN
    PERFORM set_config('sift.enable_agg', 'on', true);
    FOR line IN EXECUTE 'EXPLAIN (COSTS ON) ' || q LOOP
        IF line LIKE '%Sift Scope Summary%' THEN
            hit := true;
            m := regexp_match(line, 'rows=([0-9]+)');
            IF m IS NOT NULL THEN
                est_rows := m[1]::numeric;
            END IF;
        END IF;
    END LOOP;
    EXECUTE 'CREATE TEMP TABLE _s_on ON COMMIT DROP AS ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'CREATE TEMP TABLE _s_off ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM _s_on EXCEPT ALL SELECT * FROM _s_off)
        UNION ALL
        (SELECT * FROM _s_off EXCEPT ALL SELECT * FROM _s_on)
    ) d;
    RETURN format('%s: scope=%s rows_ok=%s diff=%s',
        label,
        hit,
        (est_rows > 0 AND est_rows <= 200),
        diff_cnt);
END $$;

-- 1a. 2-period shifted month-bucket query with jsonb_each + LEFT JOIN metric_map
BEGIN;
SELECT check_scope_unlock('month_base', $q$
WITH f_rows AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.metrics,
           CAST('cur' AS text) AS period,
           CAST((CAST(date_trunc('month', f.dt) AS date) + CAST('0 day' AS interval)) AS date) AS bdt,
           CAST(NULL AS jsonb) AS dim
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.dt >= '2026-11-15' AND f.dt <= '2026-12-15'
      AND f.member_id IN (SELECT p.member_id FROM pairs p WHERE p.group_id IN (1))
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.metrics,
           CAST('prev' AS text) AS period,
           CAST((CAST(date_trunc('month', f.dt) AS date) + CAST('1 year' AS interval)) AS date) AS bdt,
           CAST(NULL AS jsonb) AS dim
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.dt >= '2025-11-15' AND f.dt <= '2025-12-15'
      AND f.member_id IN (SELECT p.member_id FROM pairs p WHERE p.group_id IN (1))
),
parsed AS (
    SELECT r.id, r.member_id, r.bdt, r.period, r.dim,
           coalesce(mm.mapped_cat, split_part(kv.key, '_', 1)) AS cat,
           CASE WHEN mm.mapped_cat IS NOT NULL THEN nullif(mm.mapped_sub, '') ELSE nullif(split_part(kv.key, '_', 2), '') END AS sub,
           CAST((kv.value #>> '{}') AS float) AS val
    FROM f_rows r
    CROSS JOIN LATERAL jsonb_each(r.metrics) AS kv(key, value)
    LEFT JOIN metric_map mm ON mm.dim1 = r.dim1 AND mm.k = kv.key
)
SELECT cat, sub, bdt, period, dim,
       round(avg(val)::numeric, 6) AS avg_val,
       count(DISTINCT id) AS cnt_id,
       count(DISTINCT member_id) AS cnt_m,
       count(DISTINCT id) FILTER (WHERE val >= 8.0) AS hi_cnt
FROM parsed
GROUP BY cat, sub, bdt, period, dim
ORDER BY cat, sub, bdt, period
$q$);
COMMIT;

-- 1b. Same month-bucket query with MATERIALIZED member CTE
BEGIN;
SELECT check_scope_unlock('month_mat_cte', $q$
WITH tm AS MATERIALIZED (
    SELECT m.* FROM members m
    WHERE m.id IN (SELECT p.member_id FROM pairs p WHERE p.group_id IN (1))
),
f_rows AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.metrics,
           CAST('cur' AS text) AS period,
           CAST((CAST(date_trunc('month', f.dt) AS date) + CAST('0 day' AS interval)) AS date) AS bdt
    FROM facts f
    INNER JOIN tm ON tm.id = f.member_id
    WHERE f.deleted_at IS NULL
      AND f.dt >= '2026-11-15' AND f.dt <= '2026-12-15'
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.metrics,
           CAST('prev' AS text) AS period,
           CAST((CAST(date_trunc('month', f.dt) AS date) + CAST('1 year' AS interval)) AS date) AS bdt
    FROM facts f
    INNER JOIN tm ON tm.id = f.member_id
    WHERE f.deleted_at IS NULL
      AND f.dt >= '2025-11-15' AND f.dt <= '2025-12-15'
),
parsed AS (
    SELECT r.id, r.member_id, r.bdt, r.period,
           coalesce(mm.mapped_cat, split_part(kv.key, '_', 1)) AS cat,
           CASE WHEN mm.mapped_cat IS NOT NULL THEN nullif(mm.mapped_sub, '') ELSE nullif(split_part(kv.key, '_', 2), '') END AS sub,
           CAST((kv.value #>> '{}') AS float) AS val
    FROM f_rows r
    CROSS JOIN LATERAL jsonb_each(r.metrics) AS kv(key, value)
    LEFT JOIN metric_map mm ON mm.dim1 = r.dim1 AND mm.k = kv.key
)
SELECT cat, sub, bdt, period,
       round(avg(val)::numeric, 6) AS avg_val,
       count(DISTINCT id) AS cnt_id,
       count(DISTINCT member_id) AS cnt_m
FROM parsed
GROUP BY cat, sub, bdt, period
ORDER BY cat, sub, bdt, period
$q$);
COMMIT;

-- 2a. LEFT JOIN LATERAL unnest(tm.tags_single) ON true (0/1 element per member)
BEGIN;
SELECT check_scope_unlock('unnest_single', $q$
WITH tm AS MATERIALIZED (
    SELECT m.* FROM members m
    WHERE m.id IN (SELECT p.member_id FROM pairs p WHERE p.group_id IN (1))
),
f_rows AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.metrics,
           CAST('cur' AS text) AS period,
           CASE WHEN tg.val IS NULL THEN NULL ELSE jsonb_build_object('tag', tg.val) END AS dim
    FROM facts f
    INNER JOIN tm ON tm.id = f.member_id
    LEFT JOIN LATERAL unnest(tm.tags_single) AS tg(val) ON true
    WHERE f.deleted_at IS NULL
      AND f.dt >= '2026-11-15' AND f.dt <= '2026-12-15'
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.metrics,
           CAST('prev' AS text) AS period,
           CASE WHEN tg.val IS NULL THEN NULL ELSE jsonb_build_object('tag', tg.val) END AS dim
    FROM facts f
    INNER JOIN tm ON tm.id = f.member_id
    LEFT JOIN LATERAL unnest(tm.tags_single) AS tg(val) ON true
    WHERE f.deleted_at IS NULL
      AND f.dt >= '2025-11-15' AND f.dt <= '2025-12-15'
),
parsed AS (
    SELECT r.id, r.member_id, r.period, r.dim,
           coalesce(mm.mapped_cat, split_part(kv.key, '_', 1)) AS cat,
           CASE WHEN mm.mapped_cat IS NOT NULL THEN nullif(mm.mapped_sub, '') ELSE nullif(split_part(kv.key, '_', 2), '') END AS sub,
           CAST((kv.value #>> '{}') AS float) AS val
    FROM f_rows r
    CROSS JOIN LATERAL jsonb_each(r.metrics) AS kv(key, value)
    LEFT JOIN metric_map mm ON mm.dim1 = r.dim1 AND mm.k = kv.key
)
SELECT cat, sub, period, dim,
       round(avg(val)::numeric, 6) AS avg_val,
       count(DISTINCT id) AS cnt_id,
       count(DISTINCT member_id) AS cnt_m
FROM parsed
GROUP BY cat, sub, period, dim
ORDER BY cat, sub, period, dim
$q$);
COMMIT;

-- 2b. LEFT JOIN LATERAL unnest(tm.tags_multi) ON true (multi-element safe fallback)
BEGIN;
SELECT check_scope_unlock('unnest_multi', $q$
WITH tm AS MATERIALIZED (
    SELECT m.* FROM members m
    WHERE m.id IN (SELECT p.member_id FROM pairs p WHERE p.group_id IN (1))
),
f_rows AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.metrics,
           CAST('cur' AS text) AS period,
           CASE WHEN tg.val IS NULL THEN NULL ELSE jsonb_build_object('tag', tg.val) END AS dim
    FROM facts f
    INNER JOIN tm ON tm.id = f.member_id
    LEFT JOIN LATERAL unnest(tm.tags_multi) AS tg(val) ON true
    WHERE f.deleted_at IS NULL
      AND f.dt >= '2026-11-15' AND f.dt <= '2026-12-15'
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.metrics,
           CAST('prev' AS text) AS period,
           CASE WHEN tg.val IS NULL THEN NULL ELSE jsonb_build_object('tag', tg.val) END AS dim
    FROM facts f
    INNER JOIN tm ON tm.id = f.member_id
    LEFT JOIN LATERAL unnest(tm.tags_multi) AS tg(val) ON true
    WHERE f.deleted_at IS NULL
      AND f.dt >= '2025-11-15' AND f.dt <= '2025-12-15'
),
parsed AS (
    SELECT r.id, r.member_id, r.period, r.dim,
           coalesce(mm.mapped_cat, split_part(kv.key, '_', 1)) AS cat,
           CASE WHEN mm.mapped_cat IS NOT NULL THEN nullif(mm.mapped_sub, '') ELSE nullif(split_part(kv.key, '_', 2), '') END AS sub,
           CAST((kv.value #>> '{}') AS float) AS val
    FROM f_rows r
    CROSS JOIN LATERAL jsonb_each(r.metrics) AS kv(key, value)
    LEFT JOIN metric_map mm ON mm.dim1 = r.dim1 AND mm.k = kv.key
)
SELECT cat, sub, period, dim,
       round(avg(val)::numeric, 6) AS avg_val,
       count(DISTINCT id) AS cnt_id,
       count(DISTINCT member_id) AS cnt_m
FROM parsed
GROUP BY cat, sub, period, dim
ORDER BY cat, sub, period, dim
$q$);
COMMIT;

-- 3. Fact-column varchar IN (SELECT bpchar FROM ref_codes) with jsonb_each + metric_map
BEGIN;
SELECT check_scope_unlock('fact_subplan_dim', $q$
WITH f_rows AS NOT MATERIALIZED (
    SELECT f.id, f.member_id, f.dim1, f.metrics,
           CAST('cur' AS text) AS period,
           CASE WHEN f.code IN (SELECT code FROM ref_codes) THEN jsonb_build_object('code', f.code, 'kind', 'c') ELSE NULL END AS dim
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.dt >= '2026-11-15' AND f.dt <= '2026-12-15'
      AND f.member_id IN (SELECT p.member_id FROM pairs p WHERE p.group_id IN (1))
    UNION ALL
    SELECT f.id, f.member_id, f.dim1, f.metrics,
           CAST('prev' AS text) AS period,
           CASE WHEN f.code IN (SELECT code FROM ref_codes) THEN jsonb_build_object('code', f.code, 'kind', 'c') ELSE NULL END AS dim
    FROM facts f
    WHERE f.deleted_at IS NULL
      AND f.dt >= '2025-11-15' AND f.dt <= '2025-12-15'
      AND f.member_id IN (SELECT p.member_id FROM pairs p WHERE p.group_id IN (1))
),
parsed AS (
    SELECT r.id, r.member_id, r.period, r.dim,
           coalesce(mm.mapped_cat, split_part(kv.key, '_', 1)) AS cat,
           CASE WHEN mm.mapped_cat IS NOT NULL THEN nullif(mm.mapped_sub, '') ELSE nullif(split_part(kv.key, '_', 2), '') END AS sub,
           CAST((kv.value #>> '{}') AS float) AS val
    FROM f_rows r
    CROSS JOIN LATERAL jsonb_each(r.metrics) AS kv(key, value)
    LEFT JOIN metric_map mm ON mm.dim1 = r.dim1 AND mm.k = kv.key
)
SELECT cat, sub, period, dim,
       round(avg(val)::numeric, 6) AS avg_val,
       count(DISTINCT id) AS cnt_id,
       count(DISTINCT member_id) AS cnt_m
FROM parsed
GROUP BY cat, sub, period, dim
ORDER BY cat, sub, period, dim
$q$);
COMMIT;

DROP FUNCTION check_scope_unlock(text, text);
DROP TABLE facts, metric_map, pairs, members, ref_codes;
DROP EXTENSION pg_sift;
