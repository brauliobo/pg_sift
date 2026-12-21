-- Cohort costing must keep proportional stream shares when both a month (part)
-- and a day (granule) preagg exist with extra fact dimensions (src_id, dim_a):
--   1. A 31-day mid-month window (0 whole interior months) across dual scopes
--      (total, attr-dim, src_id, dim_a) uses stored preaggs with 0 streamed arms.
--   2. A selective single-scope set (31d mid-month, 62d, calendar-aligned month,
--      attr-dim) uses stored preaggs with 0 streamed arms.
--   3. A non-covering month preagg refuses with [derived_shape] on src_id/dim_a
--      instead of winning choose_preagg on a cost tie.

SET sift.test_create_format1 = off;
LOAD 'pg_sift';
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET enable_nestloop = off;
SET enable_indexscan = off;
SET enable_bitmapscan = off;

CREATE SCHEMA two_preagg_month_day_cohort;
SET search_path = two_preagg_month_day_cohort, public;

CREATE TABLE dim_scope (
    scope_id int NOT NULL,
    entity_id int NOT NULL
);
INSERT INTO dim_scope
SELECT 1, g FROM generate_series(1, 24) g
UNION ALL
SELECT 2, g FROM generate_series(1, 6) g;

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    event_date date NOT NULL,
    region text NOT NULL,
    src_id int NOT NULL,
    dim_a int NOT NULL,
    val float8 NOT NULL
);

INSERT INTO facts (id, entity_id, event_date, region, src_id, dim_a, val)
SELECT
    g,
    ((g - 1) % 24) + 1,
    date '2025-01-01' + (((g - 1) / 24) % 180),
    'r' || ((g % 3) + 1),
    (g % 4) + 1,
    (g % 5) + 1,
    ((g % 10) + 1)::float8
FROM generate_series(1, 8640) g;

VACUUM (FREEZE, ANALYZE) dim_scope, facts;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, region, src_id, dim_a, val)
WITH (key_order = 'entity_id, event_date', preagg = 'off');

CREATE INDEX by_month ON facts USING sift_preagg (entity_id, event_date)
WITH (base = 'facts_col', dims = 'region', measures = 'sum(val),count(val)', granularity = part);

CREATE INDEX by_day ON facts USING sift_preagg (entity_id, event_date)
WITH (base = 'facts_col', dims = 'region,src_id,dim_a', measures = 'sum(val),count(val)', granularity = granule);

CREATE FUNCTION pg_temp.check_case(
    case_name text,
    q text,
    expect_preagg_grans boolean,
    expect_month_refused boolean
) RETURNS text
LANGUAGE plpgsql AS $$
DECLARE
    pj jsonb;
    p jsonb;
    g jsonb;
    streamed_arms int;
    preagg_grans int;
    interm_groups int;
    month_refused boolean := false;
    parity_ok boolean;
BEGIN
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE wanted ON COMMIT DROP AS ' || q;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'CREATE TEMP TABLE got ON COMMIT DROP AS ' || q;
    parity_ok := NOT EXISTS (
        (TABLE wanted EXCEPT ALL TABLE got)
        UNION ALL
        (TABLE got EXCEPT ALL TABLE wanted)
    ) AND EXISTS (SELECT FROM wanted);
    DROP TABLE wanted, got;

    IF NOT parity_ok THEN
        RETURN case_name || ': PARITY_FAIL';
    END IF;

    IF current_setting('server_version_num')::int >= 180000 THEN
        EXECUTE 'EXPLAIN (SIFT, FORMAT JSON) ' || q INTO pj;
        month_refused := jsonb_path_exists(
            pj,
            '$[*]."Sift Refusals"[*] ? (@."Slug"=="derived_shape" && @."Candidate Index"=="by_month")'
        );
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, SIFT, FORMAT JSON) ' || q INTO pj;
        p := pj #> '{0,Plan}';
        g := p #> '{Sift,Granules}';
        streamed_arms := coalesce((p ->> 'Streamed Arms')::int, 0);
        preagg_grans := coalesce((g ->> 'Answered From Stored Aggregates')::int, 0);
        interm_groups := coalesce((p ->> 'Intermediate Groups')::int, 0);
        IF streamed_arms <> 0 OR interm_groups <> 0 OR (expect_preagg_grans AND preagg_grans < 1) THEN
            RETURN format('%s: PLAN_MISS (streamed=%s grans=%s interm=%s month_refused=%s)',
                          case_name, streamed_arms, preagg_grans, interm_groups, month_refused);
        END IF;
        IF expect_month_refused AND NOT month_refused THEN
            RETURN case_name || ': EXPECTED_MONTH_DERIVED_SHAPE_REFUSAL';
        END IF;
    END IF;
    RETURN case_name || ': OK';
END $$;

-- 1. Dual-scope 31-day mid-month window (0 whole interior months): total, attr-dim, src_id, dim_a.
SELECT pg_temp.check_case('dual_mid_31d_total', $$
    SELECT scope_id, sum(val), count(val)
    FROM facts f JOIN dim_scope s ON s.entity_id = f.entity_id
    WHERE f.event_date BETWEEN DATE '2025-02-15' AND DATE '2025-03-17'
    GROUP BY scope_id ORDER BY scope_id
$$, true, false);

SELECT pg_temp.check_case('dual_mid_31d_attr', $$
    SELECT scope_id, region, sum(val), count(val)
    FROM facts f JOIN dim_scope s ON s.entity_id = f.entity_id
    WHERE f.event_date BETWEEN DATE '2025-02-15' AND DATE '2025-03-17'
    GROUP BY scope_id, region ORDER BY scope_id, region
$$, true, false);

SELECT pg_temp.check_case('dual_mid_31d_src', $$
    SELECT scope_id, src_id, sum(val), count(val)
    FROM facts f JOIN dim_scope s ON s.entity_id = f.entity_id
    WHERE f.event_date BETWEEN DATE '2025-02-15' AND DATE '2025-03-17'
    GROUP BY scope_id, src_id ORDER BY scope_id, src_id
$$, true, true);

SELECT pg_temp.check_case('dual_mid_31d_dima', $$
    SELECT scope_id, dim_a, sum(val), count(val)
    FROM facts f JOIN dim_scope s ON s.entity_id = f.entity_id
    WHERE f.event_date BETWEEN DATE '2025-02-15' AND DATE '2025-03-17'
    GROUP BY scope_id, dim_a ORDER BY scope_id, dim_a
$$, true, true);

-- 2. Selective single-scope set: 31d mid-month, 62d, calendar-aligned month, attr-dim.
SELECT pg_temp.check_case('single_mid_31d', $$
    SELECT sum(val), count(val)
    FROM facts f
    WHERE f.entity_id IN (SELECT entity_id FROM dim_scope WHERE scope_id = 2)
      AND f.event_date BETWEEN DATE '2025-02-15' AND DATE '2025-03-17'
$$, false, false);

SELECT pg_temp.check_case('single_62d', $$
    SELECT sum(val), count(val)
    FROM facts f
    WHERE f.entity_id IN (SELECT entity_id FROM dim_scope WHERE scope_id = 2)
      AND f.event_date BETWEEN DATE '2025-02-15' AND DATE '2025-04-17'
$$, false, false);

SELECT pg_temp.check_case('single_cal_month', $$
    SELECT sum(val), count(val)
    FROM facts f
    WHERE f.entity_id IN (SELECT entity_id FROM dim_scope WHERE scope_id = 2)
      AND f.event_date BETWEEN DATE '2025-03-01' AND DATE '2025-03-31'
$$, false, false);

SELECT pg_temp.check_case('single_attr_dim', $$
    SELECT region, sum(val), count(val)
    FROM facts f
    WHERE f.entity_id IN (SELECT entity_id FROM dim_scope WHERE scope_id = 2)
      AND f.event_date BETWEEN DATE '2025-02-15' AND DATE '2025-03-17'
    GROUP BY region ORDER BY region
$$, false, false);

DROP SCHEMA two_preagg_month_day_cohort CASCADE;
