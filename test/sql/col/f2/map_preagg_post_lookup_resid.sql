-- Post-lookup residual quals referencing only mapped key/lookup/cube columns
-- evaluate on map sift_preagg cells instead of refusing with derived_shape.
-- Residual quals referencing element values (r.v) must still be refused.

\set ON_ERROR_STOP on

DROP SCHEMA IF EXISTS map_preagg_post_lookup_resid CASCADE;
CREATE SCHEMA map_preagg_post_lookup_resid;
SET search_path = map_preagg_post_lookup_resid, public;

CREATE TABLE dims (
    src_id int NOT NULL,
    k      text NOT NULL,
    c1     text,
    c2     text
) WITH (autovacuum_enabled = false);

INSERT INTO dims VALUES
    (1, 'k_ov', 'overall', NULL),
    (1, 'k_a',  'cat_a',   'sub_1'),
    (1, 'k_b',  'cat_b',   'sub_2'),
    (2, 'k_ov', 'overall', NULL),
    (2, 'k_a',  'cat_a',   'sub_1');

CREATE TABLE facts (
    id         bigint PRIMARY KEY,
    ent_id     int NOT NULL,
    src_id     int NOT NULL,
    dt         date NOT NULL,
    deleted_at timestamptz,
    doc        jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts (id, ent_id, src_id, dt, deleted_at, doc)
SELECT g::bigint,
       1 + (g % 20),
       1 + (g % 2),
       DATE '2025-01-01' + ((g % 365)::int),
       NULL,
       jsonb_build_object(
           'k_ov', round((5.0 + (g % 6))::numeric, 1),
           'k_a',  round((4.0 + (g % 7))::numeric, 1),
           'k_b',  round((3.0 + (g % 8))::numeric, 1),
           'k_c',  round((6.0 + (g % 5))::numeric, 1)
       )
FROM generate_series(1, 16000) AS g;

ANALYZE dims;
ANALYZE facts;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, src_id, dt, deleted_at, doc)
WITH (key_order = 'ent_id, dt', paths = 'doc.* float8', preagg = basic);

CREATE INDEX by_month ON facts USING sift_preagg (
    ent_id,
    date_trunc('month'::text, dt::timestamp without time zone),
    src_id
)
WITH (
    base = col_idx,
    unnest = 'doc.*',
    measures = 'avg(value), count(distinct id), count(distinct ent_id), buckets(value, 6.0, 8.0), per_fact',
    granularity = granule
)
WHERE deleted_at IS NULL;

ANALYZE facts;

CREATE TEMP TABLE res_sift (cat text, avg_v numeric, cnt_id bigint, cnt_ent bigint, hi_cnt bigint);
CREATE TEMP TABLE res_pg   (cat text, avg_v numeric, cnt_id bigint, cnt_ent bigint, hi_cnt bigint);

CREATE FUNCTION check_case(label text, q text, want_preagg boolean) RETURNS text
LANGUAGE plpgsql AS $$
DECLARE
    line text;
    plan_txt text := '';
    diff_cnt bigint;
    row_cnt bigint;
    actual_src text;
    direct_grans int;
BEGIN
    TRUNCATE res_sift, res_pg;

    EXECUTE 'INSERT INTO res_sift ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'INSERT INTO res_pg ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT count(*) INTO row_cnt FROM res_pg;
    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM res_sift EXCEPT ALL SELECT * FROM res_pg)
        UNION ALL
        (SELECT * FROM res_pg EXCEPT ALL SELECT * FROM res_sift)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION '%: parity fail (% differing rows)', label, diff_cnt;
    END IF;

    IF current_setting('server_version_num')::int >= 180000 THEN
        FOR line IN EXECUTE 'EXPLAIN (SIFT, ANALYZE, COSTS OFF) ' || q LOOP
            plan_txt := plan_txt || line || E'\n';
        END LOOP;

        actual_src   := (regexp_match(plan_txt, 'actual source: ([a-zA-Z0-9_]+)'))[1];
        direct_grans := COALESCE((regexp_match(plan_txt, '([0-9]+) direct granules'))[1]::int, 0);

        IF want_preagg THEN
            IF actual_src IS DISTINCT FROM 'by_month' OR direct_grans < 1 THEN
                RAISE EXCEPTION '%: expected by_month direct preagg, got actual=%, direct=%\n%',
                    label, COALESCE(actual_src, '<none>'), direct_grans, plan_txt;
            END IF;
        ELSE
            IF actual_src = 'by_month' OR direct_grans > 0 THEN
                RAISE EXCEPTION '%: expected by_month refusal, got actual=%, direct=%\n%',
                    label, COALESCE(actual_src, '<none>'), direct_grans, plan_txt;
            END IF;
        END IF;
    END IF;

    RETURN format('%s: ok (rows=%s, diff=%s, preagg=%s)', label, row_cnt, diff_cnt, want_preagg);
END $$;

-- 1. Post-lookup COALESCE(d.c1, split_part(r.k, '_', 1)) = 'overall'
SELECT check_case('coalesce_overall', $q$
    SELECT COALESCE(d.c1, split_part(r.k, '_', 1)) AS cat,
           round(avg((r.v #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS cnt_id,
           count(DISTINCT f.ent_id) AS cnt_ent,
           count(DISTINCT f.id) FILTER (WHERE (r.v #>> '{}')::float8 >= 8.0) AS hi_cnt
    FROM facts f
    CROSS JOIN LATERAL jsonb_each(f.doc) AS r(k, v)
    LEFT JOIN dims d ON d.src_id = f.src_id AND d.k = r.k
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-02-01' AND f.dt < DATE '2025-11-01'
      AND f.ent_id BETWEEN 1 AND 12
      AND COALESCE(d.c1, split_part(r.k, '_', 1)) = 'overall'
    GROUP BY 1
$q$, true);

-- 2. NULL lookup misses: d.c1 IS NULL
SELECT check_case('null_lookup_miss', $q$
    SELECT COALESCE(d.c1, r.k) AS cat,
           round(avg((r.v #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS cnt_id,
           count(DISTINCT f.ent_id) AS cnt_ent,
           count(DISTINCT f.id) FILTER (WHERE (r.v #>> '{}')::float8 >= 8.0) AS hi_cnt
    FROM facts f
    CROSS JOIN LATERAL jsonb_each(f.doc) AS r(k, v)
    LEFT JOIN dims d ON d.src_id = f.src_id AND d.k = r.k
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-02-01' AND f.dt < DATE '2025-11-01'
      AND f.ent_id BETWEEN 1 AND 12
      AND d.c1 IS NULL
    GROUP BY 1
$q$, true);

-- 3. NULL result of residual qual must be dropped (non-strict so LEFT JOIN stays outer)
SELECT check_case('null_resid_dropped', $q$
    SELECT COALESCE(d.c1, r.k) AS cat,
           round(avg((r.v #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS cnt_id,
           count(DISTINCT f.ent_id) AS cnt_ent,
           count(DISTINCT f.id) FILTER (WHERE (r.v #>> '{}')::float8 >= 8.0) AS hi_cnt
    FROM facts f
    CROSS JOIN LATERAL jsonb_each(f.doc) AS r(k, v)
    LEFT JOIN dims d ON d.src_id = f.src_id AND d.k = r.k
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-02-01' AND f.dt < DATE '2025-11-01'
      AND f.ent_id BETWEEN 1 AND 12
      AND (CASE WHEN r.k = 'k_c' THEN NULL ELSE COALESCE(d.c2, r.k) = 'sub_1' END)
    GROUP BY 1
$q$, true);

-- 4. Multi-key filter with GROUP BY
SELECT check_case('multi_key_grouped', $q$
    SELECT COALESCE(d.c1, split_part(r.k, '_', 1)) AS cat,
           round(avg((r.v #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS cnt_id,
           count(DISTINCT f.ent_id) AS cnt_ent,
           count(DISTINCT f.id) FILTER (WHERE (r.v #>> '{}')::float8 >= 8.0) AS hi_cnt
    FROM facts f
    CROSS JOIN LATERAL jsonb_each(f.doc) AS r(k, v)
    LEFT JOIN dims d ON d.src_id = f.src_id AND d.k = r.k
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-02-01' AND f.dt < DATE '2025-11-01'
      AND f.ent_id BETWEEN 1 AND 12
      AND COALESCE(d.c1, split_part(r.k, '_', 1)) IN ('overall', 'cat_a', 'k')
    GROUP BY 1
$q$, true);

-- 5. Multi-key filter ungrouped overall COUNT(DISTINCT f.id) across surviving keys
SELECT check_case('multi_key_ungrouped', $q$
    SELECT 'all'::text AS cat,
           round(avg((r.v #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS cnt_id,
           count(DISTINCT f.ent_id) AS cnt_ent,
           count(DISTINCT f.id) FILTER (WHERE (r.v #>> '{}')::float8 >= 8.0) AS hi_cnt
    FROM facts f
    CROSS JOIN LATERAL jsonb_each(f.doc) AS r(k, v)
    LEFT JOIN dims d ON d.src_id = f.src_id AND d.k = r.k
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-02-01' AND f.dt < DATE '2025-11-01'
      AND f.ent_id BETWEEN 1 AND 12
      AND COALESCE(d.c1, split_part(r.k, '_', 1)) IN ('overall', 'cat_a')
$q$, true);

-- 6. Unsafe element-value (r.v) residual must still be refused by map preagg
SELECT check_case('unsafe_elem_val_resid_refused', $q$
    SELECT COALESCE(d.c1, split_part(r.k, '_', 1)) AS cat,
           round(avg((r.v #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS cnt_id,
           count(DISTINCT f.ent_id) AS cnt_ent,
           count(DISTINCT f.id) FILTER (WHERE (r.v #>> '{}')::float8 >= 8.0) AS hi_cnt
    FROM facts f
    CROSS JOIN LATERAL jsonb_each(f.doc) AS r(k, v)
    LEFT JOIN dims d ON d.src_id = f.src_id AND d.k = r.k
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-02-01' AND f.dt < DATE '2025-11-01'
      AND f.ent_id BETWEEN 1 AND 12
      AND (r.v #>> '{}')::float8 + (CASE WHEN d.c1 = 'overall' THEN 1.0 ELSE 0.0 END) >= 7.0
    GROUP BY 1
$q$, false);

DROP SCHEMA map_preagg_post_lookup_resid CASCADE;
