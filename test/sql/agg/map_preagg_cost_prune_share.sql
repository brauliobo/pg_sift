-- Synthetic regression test: map sift_preagg cost pricing scales kept_cells,
-- summary_bytes, and est_rows by the base scan's pruned granule share once,
-- recognizes semi/inner equi-joins and non-leading zone-pruned range quals,
-- and does not veto a preagg at runtime solely because pruning is unknown.
--
-- Asserts exact parity between sift-off and sift-on, plus plan labels only
-- (no timing assertions).

SET sift.test_create_format1 = off;
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '256MB';
SET sift.explain_refusals = on;

CREATE TABLE mpc_facts (
    id          int NOT NULL,
    entity_id   int NOT NULL,
    src_id      int NOT NULL,
    ts          date NOT NULL,
    deleted_at  timestamp,
    doc         jsonb NOT NULL
);

CREATE TABLE mpc_mem (
    grp_id      int NOT NULL,
    entity_id   int NOT NULL,
    deleted_at  timestamp
);

CREATE TABLE mpc_maps (
    src_id      int NOT NULL,
    src_key     text NOT NULL,
    out_k1      text NOT NULL,
    out_k2      text
);

INSERT INTO mpc_facts (id, entity_id, src_id, ts, deleted_at, doc)
SELECT
    g,
    1 + ((g - 1) % 200),
    1 + ((g - 1) % 4),
    DATE '2024-01-01' + ((g - 1) / 200) % 730,
    NULL,
    jsonb_build_object(
        'a_1', round((5.0 + ((g * 7) % 50) / 10.0)::numeric, 1),
        'b_1', round((5.0 + ((g * 11) % 50) / 10.0)::numeric, 1),
        'c_1', round((5.0 + ((g * 13) % 50) / 10.0)::numeric, 1),
        'd_1', round((5.0 + ((g * 17) % 50) / 10.0)::numeric, 1),
        'e_1', round((5.0 + ((g * 19) % 50) / 10.0)::numeric, 1)
    )
-- 80000 rows span 200 entities across 20+ months (~50 granules) so calendar-month
-- and mid-month pruning shares differentiate monthly, daily, and raw plans.
FROM generate_series(1, 80000) AS g;

INSERT INTO mpc_mem (grp_id, entity_id, deleted_at)
SELECT 1, e, NULL::timestamp FROM generate_series(1, 40) AS e
UNION ALL
SELECT 2, e, NULL::timestamp FROM generate_series(1, 200) AS e
UNION ALL
SELECT 3, 1, NULL::timestamp;

INSERT INTO mpc_maps (src_id, src_key, out_k1, out_k2)
SELECT s, k, 'cat_' || left(k, 1), 'sub_' || s
FROM generate_series(1, 4) AS s,
     unnest(ARRAY['a_1','b_1','c_1','d_1','e_1']) AS k;

CREATE INDEX mpc_mem_grp_ent_idx ON mpc_mem (grp_id, entity_id) WHERE deleted_at IS NULL;

SET client_min_messages = warning;

CREATE INDEX mpc_facts_col ON mpc_facts USING sift_col (id, entity_id, src_id, ts, deleted_at, doc)
WITH (key_order = 'entity_id, ts', paths = 'doc.* float8', preagg = basic);

CREATE INDEX mpc_facts_m_preagg ON mpc_facts
USING sift_preagg (entity_id, date_trunc('month', ts::timestamp without time zone), src_id)
WITH (
    base = mpc_facts_col,
    unnest = 'doc.*',
    measures = 'avg(value), count(distinct id), count(distinct entity_id), buckets(value, 6.0, 8.0), per_fact',
    granularity = granule
)
WHERE (deleted_at IS NULL);

CREATE INDEX mpc_facts_d_preagg ON mpc_facts
USING sift_preagg (entity_id, ts, src_id)
WITH (
    base = mpc_facts_col,
    unnest = 'doc.*',
    measures = 'avg(value), count(distinct id), count(distinct entity_id), buckets(value, 6.0, 8.0), per_fact',
    granularity = granule
)
WHERE (deleted_at IS NULL);

RESET client_min_messages;

VACUUM ANALYZE mpc_facts, mpc_mem, mpc_maps;

CREATE FUNCTION pg_temp.check_mpc_case(
    case_name text,
    sql_text  text,
    want_pat  text,
    forbid_pat text DEFAULT NULL
) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    off_rows jsonb;
    on_rows  jsonb;
    line_txt text;
    plan_txt text;
BEGIN
    SET LOCAL client_min_messages = warning;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', sql_text) INTO off_rows;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', sql_text) INTO on_rows;

    IF off_rows IS DISTINCT FROM on_rows THEN
        RAISE EXCEPTION '[%] parity mismatch', case_name;
    END IF;

    IF current_setting('server_version_num')::int >= 180000 THEN
        plan_txt := '';
        FOR line_txt IN
            EXECUTE 'EXPLAIN (SIFT) ' || sql_text
        LOOP
            plan_txt := plan_txt || E'\n' || line_txt;
        END LOOP;

        IF want_pat IS NOT NULL AND position(want_pat IN plan_txt) = 0 THEN
            RETURN format('%s: FAIL (missing %s)', case_name, want_pat);
        END IF;
        IF forbid_pat IS NOT NULL AND position(forbid_pat IN plan_txt) > 0 THEN
            RETURN format('%s: FAIL (found forbidden %s)', case_name, forbid_pat);
        END IF;
    END IF;
    RETURN format('%s: ok', case_name);
END;
$$;

SELECT pg_temp.check_mpc_case(
    'cal_month_semi_20pct',
    $q$
    WITH f AS NOT MATERIALIZED (
        SELECT id, entity_id, src_id, doc, 'cur'::text AS period
        FROM mpc_facts
        WHERE deleted_at IS NULL
          AND ts >= DATE '2025-08-01' AND ts <= DATE '2025-08-31'
          AND entity_id IN (SELECT entity_id FROM mpc_mem WHERE deleted_at IS NULL AND grp_id = 1)
        UNION ALL
        SELECT id, entity_id, src_id, doc, 'prev'::text AS period
        FROM mpc_facts
        WHERE deleted_at IS NULL
          AND ts >= DATE '2024-08-01' AND ts <= DATE '2024-08-31'
          AND entity_id IN (SELECT entity_id FROM mpc_mem WHERE deleted_at IS NULL AND grp_id = 1)
    )
    SELECT period,
           coalesce(m.out_k1, split_part(r.key, '_', 1)) AS k1,
           m.out_k2 AS k2,
           round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS cnt_id,
           count(DISTINCT f.entity_id) AS cnt_ent,
           count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS hi_cnt,
           count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 < 6.0) AS lo_cnt
    FROM f
    CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
    LEFT JOIN mpc_maps m ON m.src_id = f.src_id AND m.src_key = r.key
    GROUP BY 1, 2, 3
    ORDER BY 1, 2, 3
    $q$,
    'Derived Index: mpc_facts_m_preagg'
);

SELECT pg_temp.check_mpc_case(
    'cal_month_semi_100pct',
    $q$
    WITH f AS NOT MATERIALIZED (
        SELECT id, entity_id, src_id, doc, 'cur'::text AS period
        FROM mpc_facts
        WHERE deleted_at IS NULL
          AND ts >= DATE '2025-08-01' AND ts <= DATE '2025-08-31'
          AND entity_id IN (SELECT entity_id FROM mpc_mem WHERE deleted_at IS NULL AND grp_id = 2)
        UNION ALL
        SELECT id, entity_id, src_id, doc, 'prev'::text AS period
        FROM mpc_facts
        WHERE deleted_at IS NULL
          AND ts >= DATE '2024-08-01' AND ts <= DATE '2024-08-31'
          AND entity_id IN (SELECT entity_id FROM mpc_mem WHERE deleted_at IS NULL AND grp_id = 2)
    )
    SELECT period,
           coalesce(m.out_k1, split_part(r.key, '_', 1)) AS k1,
           m.out_k2 AS k2,
           round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS cnt_id,
           count(DISTINCT f.entity_id) AS cnt_ent,
           count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS hi_cnt,
           count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 < 6.0) AS lo_cnt
    FROM f
    CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
    LEFT JOIN mpc_maps m ON m.src_id = f.src_id AND m.src_key = r.key
    GROUP BY 1, 2, 3
    ORDER BY 1, 2, 3
    $q$,
    '[cost]'
);

-- Mid-month daily cube is not vetoed by [cost]; it is evaluated per granule.
SELECT pg_temp.check_mpc_case(
    'mid_month_semi_20pct',
    $q$
    WITH f AS NOT MATERIALIZED (
        SELECT id, entity_id, src_id, doc, 'cur'::text AS period
        FROM mpc_facts
        WHERE deleted_at IS NULL
          AND ts >= DATE '2025-08-15' AND ts <= DATE '2025-09-14'
          AND entity_id IN (SELECT entity_id FROM mpc_mem WHERE deleted_at IS NULL AND grp_id = 1)
        UNION ALL
        SELECT id, entity_id, src_id, doc, 'prev'::text AS period
        FROM mpc_facts
        WHERE deleted_at IS NULL
          AND ts >= DATE '2024-08-15' AND ts <= DATE '2024-09-14'
          AND entity_id IN (SELECT entity_id FROM mpc_mem WHERE deleted_at IS NULL AND grp_id = 1)
    )
    SELECT period,
           coalesce(m.out_k1, split_part(r.key, '_', 1)) AS k1,
           m.out_k2 AS k2,
           round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS cnt_id,
           count(DISTINCT f.entity_id) AS cnt_ent,
           count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS hi_cnt,
           count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 < 6.0) AS lo_cnt
    FROM f
    CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
    LEFT JOIN mpc_maps m ON m.src_id = f.src_id AND m.src_key = r.key
    GROUP BY 1, 2, 3
    ORDER BY 1, 2, 3
    $q$,
    NULL,
    'no_matching_cube'
);

-- Tiny pruned range where the base scan is genuinely cheaper still declines on [cost].
SELECT pg_temp.check_mpc_case(
    'tiny_range_decline',
    $q$
    SELECT coalesce(m.out_k1, split_part(r.key, '_', 1)) AS k1,
           m.out_k2 AS k2,
           round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS cnt_id
    FROM mpc_facts f
    CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
    LEFT JOIN mpc_maps m ON m.src_id = f.src_id AND m.src_key = r.key
    WHERE f.deleted_at IS NULL
      AND f.ts = DATE '2025-08-01'
      AND f.entity_id IN (SELECT entity_id FROM mpc_mem WHERE deleted_at IS NULL AND grp_id = 3)
    GROUP BY 1, 2
    ORDER BY 1, 2
    $q$,
    '[cost]'
);

DROP TABLE mpc_maps, mpc_mem, mpc_facts CASCADE;
DROP EXTENSION pg_sift;
