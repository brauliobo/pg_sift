SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS install_sift \gset
\if :install_sift
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET jit = off;
SET sift.enable_agg = on;
SET sift.enable_scan = on;
SET sift.enable_col_scan = on;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE SCHEMA map_preagg_coldelta_unqueried;
SET search_path = map_preagg_coldelta_unqueried, public;

CREATE TABLE facts (
    id bigint NOT NULL,
    ent_id int NOT NULL,
    dt date NOT NULL,
    c1 int NOT NULL,
    flag int NOT NULL,
    doc jsonb NOT NULL
);

INSERT INTO facts
SELECT
    g,
    1 + (g % 500),
    DATE '2025-01-01' + ((g - 1) / 500),
    (g % 4),
    CASE WHEN g % 5 = 0 THEN 0 ELSE 1 END,
    jsonb_build_object(
        'm', jsonb_build_object(
            'k1', ((g % 10) + 1),
            'k2', (((g + 3) % 10) + 1),
            'k3', (((g + 7) % 10) + 1),
            'k4', (((g + 11) % 10) + 1)
        )
    )
FROM generate_series(1, 20000) g;
VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, dt, c1, flag, doc)
    WITH (key_order = 'dt, ent_id', paths = 'doc.m.* float8', preagg = 'off');

CREATE INDEX by_month ON facts USING sift_preagg (ent_id, date_trunc('month', dt::timestamp), c1)
    WITH (
        unnest = 'doc.m.*',
        granularity = 'granule',
        refresh = 'manual',
        measures = 'avg(value), count(value), count(distinct id)'
    );

CREATE INDEX by_month_active ON facts USING sift_preagg (ent_id, date_trunc('month', dt::timestamp), c1)
    WITH (
        unnest = 'doc.m.*',
        granularity = 'granule',
        refresh = 'manual',
        measures = 'avg(value), count(value)'
    ) WHERE flag = 1;

CREATE FUNCTION pg_temp.check_query(p_tag text, p_sql text)
RETURNS TABLE(tag text, parity_ok boolean, direct_ok boolean, residual_zero boolean, fallback text)
LANGUAGE plpgsql AS $$
DECLARE
    d1 bigint;
    d2 bigint;
    p jsonb;
    n jsonb;
    n_dir int;
    n_res int;
    fb text;
BEGIN
    EXECUTE 'CREATE TEMP TABLE q_sift AS ' || p_sql;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE q_pg AS ' || p_sql;
    RESET sift.enable_agg;
    RESET sift.enable_scan;
    RESET sift.enable_col_scan;

    SELECT count(*) INTO d1 FROM (SELECT * FROM q_sift EXCEPT ALL SELECT * FROM q_pg) t;
    SELECT count(*) INTO d2 FROM (SELECT * FROM q_pg EXCEPT ALL SELECT * FROM q_sift) t;
    DROP TABLE q_sift, q_pg;

    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || p_sql INTO p;
    n := p->0->'Plan';
    n_dir := COALESCE((n->'Sift'->'Derived Coverage'->>'Direct Granules')::int, 0);
    n_res := COALESCE((n->'Sift'->'Derived Coverage'->>'Residual Granules')::int, 0);
    fb := COALESCE(n->'Sift'->'Derived Coverage'->>'Fallback Reason', 'none');

    RETURN QUERY SELECT p_tag, (d1 = 0 AND d2 = 0), (n_dir >= 9), (n_res = 0), fb;
END $$;

-- 1. Clean baseline
SELECT * FROM pg_temp.check_query(
    'clean',
    $q$
    SELECT e.key, count(e.value::float8) AS cnt, round(avg(e.value::float8)::numeric, 6) AS avg_v, count(DISTINCT id) AS d_id
    FROM facts
    CROSS JOIN LATERAL jsonb_each_text(doc->'m') e
    WHERE ent_id IN (1, 2, 3, 4, 5, 6)
      AND dt >= DATE '2025-01-01' AND dt < DATE '2025-03-01'
    GROUP BY e.key
    ORDER BY e.key
    $q$
);

-- 2. Update unqueried dimension c1 on unrelated entity: must stay 100% direct hit, 0 residual, 0 diffs
UPDATE facts SET c1 = (c1 + 1) % 4 WHERE ent_id = 498;

SELECT * FROM pg_temp.check_query(
    'unqueried_dim_update',
    $q$
    SELECT e.key, count(e.value::float8) AS cnt, round(avg(e.value::float8)::numeric, 6) AS avg_v, count(DISTINCT id) AS d_id
    FROM facts
    CROSS JOIN LATERAL jsonb_each_text(doc->'m') e
    WHERE ent_id IN (1, 2, 3, 4, 5, 6)
      AND dt >= DATE '2025-01-01' AND dt < DATE '2025-03-01'
    GROUP BY e.key
    ORDER BY e.key
    $q$
);

-- 3. Same unqueried dim update with partial preagg (WHERE flag = 1): also 100% direct hit
SELECT * FROM pg_temp.check_query(
    'partial_unqueried_dim_update',
    $q$
    SELECT e.key, count(e.value::float8), round(avg(e.value::float8)::numeric, 6)
    FROM facts
    CROSS JOIN LATERAL jsonb_each_text(doc->'m') e
    WHERE flag = 1
      AND ent_id IN (1, 2, 3, 4, 5, 6)
      AND dt >= DATE '2025-01-01' AND dt < DATE '2025-03-01'
    GROUP BY e.key
    ORDER BY e.key
    $q$
);

-- 4. Update c1 on a queried entity and query WITH c1 in GROUP BY: must preserve exact parity
UPDATE facts SET c1 = (c1 + 2) % 4 WHERE ent_id = 2 AND dt < DATE '2025-01-15';

SELECT tag, parity_ok FROM pg_temp.check_query(
    'queried_c1_groupby',
    $q$
    SELECT c1, e.key, count(e.value::float8) AS cnt, round(avg(e.value::float8)::numeric, 6) AS avg_v, count(DISTINCT id) AS d_id
    FROM facts
    CROSS JOIN LATERAL jsonb_each_text(doc->'m') e
    WHERE ent_id IN (1, 2, 3, 4, 5, 6)
      AND dt >= DATE '2025-01-01' AND dt < DATE '2025-03-01'
    GROUP BY c1, e.key
    ORDER BY c1, e.key
    $q$
);

-- 5. Update queried dimension (ent_id) and measure (doc): must preserve exact parity
UPDATE facts SET ent_id = 2 WHERE id IN (10, 510, 1010);
UPDATE facts SET doc = jsonb_set(doc, '{m,k1}', '99'::jsonb) WHERE id IN (2, 502);

SELECT tag, parity_ok FROM pg_temp.check_query(
    'queried_dim_and_measure_update',
    $q$
    SELECT e.key, count(e.value::float8) AS cnt, round(avg(e.value::float8)::numeric, 6) AS avg_v, count(DISTINCT id) AS d_id
    FROM facts
    CROSS JOIN LATERAL jsonb_each_text(doc->'m') e
    WHERE ent_id IN (1, 2, 3, 4, 5, 6)
      AND dt >= DATE '2025-01-01' AND dt < DATE '2025-03-01'
    GROUP BY e.key
    ORDER BY e.key
    $q$
);

-- 6. Update partial preagg predicate column (flag): must preserve exact parity
UPDATE facts SET flag = 0 WHERE ent_id = 2 AND dt < DATE '2025-01-20';
UPDATE facts SET flag = 1 WHERE ent_id = 3 AND dt < DATE '2025-01-20' AND flag = 0;

SELECT tag, parity_ok FROM pg_temp.check_query(
    'partial_pred_col_update',
    $q$
    SELECT e.key, count(e.value::float8), round(avg(e.value::float8)::numeric, 6)
    FROM facts
    CROSS JOIN LATERAL jsonb_each_text(doc->'m') e
    WHERE flag = 1
      AND ent_id IN (1, 2, 3, 4, 5, 6)
      AND dt >= DATE '2025-01-01' AND dt < DATE '2025-03-01'
    GROUP BY e.key
    ORDER BY e.key
    $q$
);

-- 7. Delete + unqueried dim update in the same table: exact parity
DELETE FROM facts WHERE id IN (1, 501, 1001);

SELECT tag, parity_ok FROM pg_temp.check_query(
    'delete_plus_coldelta',
    $q$
    SELECT e.key, count(e.value::float8) AS cnt, round(avg(e.value::float8)::numeric, 6) AS avg_v, count(DISTINCT id) AS d_id
    FROM facts
    CROSS JOIN LATERAL jsonb_each_text(doc->'m') e
    WHERE ent_id IN (1, 2, 3, 4, 5, 6)
      AND dt >= DATE '2025-01-01' AND dt < DATE '2025-03-01'
    GROUP BY e.key
    ORDER BY e.key
    $q$
);

DROP SCHEMA map_preagg_coldelta_unqueried CASCADE;
\if :install_sift
DROP EXTENSION pg_sift;
\endif
