-- Rolling-window and attribute-breakdown map preaggs over a composite
-- key_order (ent_id, dt) with a selective MATERIALIZED CTE semi-join and
-- 2-period UNION ALL range join must not be falsely cost-vetoed.

\set ON_ERROR_STOP on
SET client_min_messages = warning;
SELECT NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'pg_sift') AS install_sift \gset
\if :install_sift
CREATE EXTENSION pg_sift;
\endif
LOAD 'pg_sift';
SET sift.async_maintenance = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET maintenance_work_mem = '96MB';

DROP SCHEMA IF EXISTS map_preagg_rolling_cost CASCADE;
CREATE SCHEMA map_preagg_rolling_cost;
SET search_path = map_preagg_rolling_cost, public;

CREATE UNLOGGED TABLE ents(ent_id int PRIMARY KEY, grp int NOT NULL);
INSERT INTO ents SELECT i, i % 27 FROM generate_series(1, 270) i;

-- 48k skewed rows across (ent_id, dt): ent_id 1..10 (3.7% of ents) are dense,
-- remaining entities are sparser across two years.
CREATE UNLOGGED TABLE facts(
    id bigint PRIMARY KEY,
    ent_id int NOT NULL,
    dt date NOT NULL,
    dim1 int NOT NULL,
    dim2 int NOT NULL,
    dim3 int NOT NULL,
    dim4 int NOT NULL,
    deleted_at timestamptz,
    m jsonb NOT NULL
);

INSERT INTO facts
SELECT g::bigint,
       CASE WHEN g <= 24000 THEN 1 + ((g - 1) % 10)
            ELSE 11 + ((g - 24001) % 260) END,
       DATE '2024-01-01' + (((g * 7) % 730)::int),
       g % 4,
       g % 3,
       g % 3,
       g % 5,
       CASE WHEN g % 50 = 0 THEN timestamptz '2025-01-01 00:00:00Z' ELSE NULL END,
       jsonb_build_object(
           'k1', 5.0 + (g % 5),
           'k2', 4.0 + (g % 6),
           'k3', 6.0 + (g % 4),
           'k4', 7.0 + (g % 3),
           'k5', 5.5 + (g % 4),
           'k6', 6.5 + (g % 3)
       )
FROM generate_series(1, 48000) g;

VACUUM (FREEZE, ANALYZE) ents, facts;

CREATE INDEX facts_col ON facts USING sift_col(id, ent_id, dt, dim1, dim2, dim3, dim4, deleted_at, m)
WITH (key_order = 'ent_id, dt', paths = 'm.* float8', preagg = 'off');

CREATE INDEX by_month ON facts USING sift_preagg(ent_id, date_trunc('month', dt::timestamp), dim1)
WITH (base = 'facts_col', unnest = 'm.*',
      measures = 'avg(value), count(distinct id), count(distinct ent_id), buckets(value, 6.0, 8.0), per_fact',
      granularity = granule)
WHERE deleted_at IS NULL;

CREATE INDEX by_day ON facts USING sift_preagg(ent_id, dt, dim1)
WITH (base = 'facts_col', unnest = 'm.*',
      measures = 'avg(value), count(distinct id), count(distinct ent_id), buckets(value, 6.0, 8.0), per_fact',
      granularity = granule)
WHERE deleted_at IS NULL;

CREATE INDEX by_month_attrs ON facts USING sift_preagg(ent_id, date_trunc('month', dt::timestamp), dim1, dim2, dim3, dim4)
WITH (base = 'facts_col', unnest = 'm.*',
      measures = 'avg(value), count(distinct id), count(distinct ent_id), buckets(value, 6.0, 8.0), per_fact',
      granularity = granule)
WHERE deleted_at IS NULL;

CREATE INDEX by_day_attrs ON facts USING sift_preagg(ent_id, dt, dim1, dim2, dim3, dim4)
WITH (base = 'facts_col', unnest = 'm.*',
      measures = 'avg(value), count(distinct id), count(distinct ent_id), buckets(value, 6.0, 8.0), per_fact',
      granularity = granule)
WHERE deleted_at IS NULL;

ANALYZE facts;

DO $$
DECLARE
    c record;
    q text;
    plan_txt text;
    line text;
    diff_cnt bigint;
    derived_idx text;
    direct_grans int;
    vetoed boolean;
BEGIN
    FOR c IN SELECT * FROM (VALUES
        ('cal_plain',    false, DATE '2025-03-01', DATE '2025-03-31', DATE '2024-03-01', DATE '2024-03-31'),
        ('roll31_plain', false, DATE '2025-03-10', DATE '2025-04-09', DATE '2024-03-10', DATE '2024-04-09'),
        ('roll62_plain', false, DATE '2025-02-10', DATE '2025-04-12', DATE '2024-02-10', DATE '2024-04-12'),
        ('cal_dim4',     true,  DATE '2025-03-01', DATE '2025-03-31', DATE '2024-03-01', DATE '2024-03-31'),
        ('roll31_dim4',  true,  DATE '2025-03-10', DATE '2025-04-09', DATE '2024-03-10', DATE '2024-04-09'),
        ('roll62_dim4',  true,  DATE '2025-02-10', DATE '2025-04-12', DATE '2024-02-10', DATE '2024-04-12')
    ) AS cases(tag, by_dim4, lo1, hi1, lo2, hi2) LOOP
        q := format($q$
            WITH chosen AS MATERIALIZED (SELECT ent_id FROM ents WHERE ent_id <= 10),
                 active AS NOT MATERIALIZED (
                   SELECT id, ent_id, dim1, dim4, m, 1 AS slot FROM facts JOIN chosen USING (ent_id)
                   WHERE deleted_at IS NULL AND dt >= %L AND dt <= %L
                   UNION ALL
                   SELECT id, ent_id, dim1, dim4, m, 2 AS slot FROM facts JOIN chosen USING (ent_id)
                   WHERE deleted_at IS NULL AND dt >= %L AND dt <= %L
                 )
            SELECT slot, %s r.key,
                   round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
                   count(DISTINCT id) AS n_facts,
                   count(DISTINCT ent_id) AS n_ents
            FROM active CROSS JOIN LATERAL jsonb_each(m) r(key, value)
            GROUP BY 1, 2%s
        $q$,
            c.lo1, c.hi1, c.lo2, c.hi2,
            CASE WHEN c.by_dim4 THEN 'dim4,' ELSE '' END,
            CASE WHEN c.by_dim4 THEN ', 3' ELSE '' END);

        EXECUTE 'CREATE TEMP TABLE res_sift ON COMMIT DROP AS ' || q;
        PERFORM set_config('sift.enable_agg', 'off', true);
        EXECUTE 'CREATE TEMP TABLE res_pg ON COMMIT DROP AS ' || q;
        PERFORM set_config('sift.enable_agg', 'on', true);

        SELECT count(*) INTO diff_cnt FROM (
            (TABLE res_sift EXCEPT ALL TABLE res_pg)
            UNION ALL
            (TABLE res_pg EXCEPT ALL TABLE res_sift)
        ) d;
        IF diff_cnt <> 0 OR NOT EXISTS (TABLE res_sift) THEN
            RAISE EXCEPTION 'parity fail on %: diff=%', c.tag, diff_cnt;
        END IF;
        DROP TABLE res_sift, res_pg;

        IF current_setting('server_version_num')::int >= 180000 THEN
            plan_txt := '';
            FOR line IN EXECUTE 'EXPLAIN (SIFT, ANALYZE, COSTS OFF) ' || q LOOP
                plan_txt := plan_txt || line || E'\n';
            END LOOP;

            derived_idx := (regexp_match(plan_txt, 'Derived Index: ([a-zA-Z0-9_]+)'))[1];
            direct_grans := COALESCE((regexp_match(plan_txt, '([0-9]+) direct granules'))[1]::int, 0);
            vetoed := plan_txt ~ 'fallback reason: cube_cost_exceeds_raw';

            IF derived_idx IS NULL OR direct_grans < 1 OR vetoed THEN
                RAISE EXCEPTION 'coverage fail on %: derived=% direct=% vetoed=%\n%',
                    c.tag, COALESCE(derived_idx, '<none>'), direct_grans, vetoed, plan_txt;
            END IF;
        END IF;
    END LOOP;
END $$;

SELECT 'ok' AS rolling_window_cost_check;

RESET search_path;
DROP SCHEMA map_preagg_rolling_cost CASCADE;
RESET maintenance_work_mem;
RESET work_mem;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET jit;
RESET sift.async_maintenance;
\if :install_sift
DROP EXTENSION pg_sift;
\endif
RESET client_min_messages;
