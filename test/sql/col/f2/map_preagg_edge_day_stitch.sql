-- A month+day map preagg pair stays eligible at plan time when a window has
-- partial edge days, while a month-only index (without a day cube) is not
-- selected as a month+day stitch pair.
\set ON_ERROR_STOP on
DROP SCHEMA IF EXISTS map_preagg_edge_day_stitch CASCADE;
CREATE SCHEMA map_preagg_edge_day_stitch;
SET search_path = map_preagg_edge_day_stitch, public;

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    ent_id int NOT NULL,
    src_id int NOT NULL,
    d date NOT NULL,
    deleted_at timestamptz,
    m jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts (id, ent_id, src_id, d, deleted_at, m)
SELECT g::bigint,
       1 + ((g - 1) % 200),
       1 + ((g - 1) % 4),
       DATE '2025-01-01' + (((g - 1) % 365)::int),
       NULL,
       jsonb_build_object(
           'k1', 5.0 + ((g % 5)::float8),
           'k2', 4.0 + ((g % 6)::float8)
       )
FROM generate_series(1, 16000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, ent_id, src_id, d, deleted_at, m)
WITH (
    key_order = 'ent_id, d',
    paths = 'm.* float8'
);

CREATE INDEX by_month ON facts USING sift_preagg (ent_id, date_trunc('month', d::timestamp), src_id)
WITH (
    base = facts_col,
    unnest = 'm.*',
    measures = 'avg(value), count(distinct id), count(distinct ent_id), buckets(value, 6.0, 8.0), per_fact',
    granularity = granule
) WHERE (deleted_at IS NULL);

CREATE INDEX by_day ON facts USING sift_preagg (ent_id, d, src_id)
WITH (
    base = facts_col,
    unnest = 'm.*',
    measures = 'avg(value), count(distinct id), count(distinct ent_id), buckets(value, 6.0, 8.0), per_fact',
    granularity = granule
) WHERE (deleted_at IS NULL);

ANALYZE facts;

DO $$
DECLARE
    q_aligned text := $q$
        SELECT r.key,
               round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
               count(DISTINCT f.id) AS n_facts
        FROM facts f
        CROSS JOIN LATERAL jsonb_each(f.m) r(key, value)
        WHERE f.deleted_at IS NULL
          AND f.d >= DATE '2025-02-01'
          AND f.d <= DATE '2025-08-31'
        GROUP BY 1
    $q$;
    q_edge text := $q$
        SELECT r.key,
               round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
               count(DISTINCT f.id) AS n_facts
        FROM facts f
        CROSS JOIN LATERAL jsonb_each(f.m) r(key, value)
        WHERE f.deleted_at IS NULL
          AND f.d >= DATE '2025-01-31'
          AND f.d <= DATE '2025-08-31'
        GROUP BY 1
    $q$;
    line text;
    plan_aligned text := '';
    plan_edge text := '';
    plan_month_only text := '';
    diff_cnt bigint;
    aligned_direct int;
    aligned_scanned int;
    edge_direct int;
    edge_scanned int;
BEGIN
    CREATE TEMP TABLE res_sift ON COMMIT DROP AS SELECT ''::text AS k, 0::numeric AS avg_v, 0::bigint AS n_facts WHERE false;
    CREATE TEMP TABLE res_pg   ON COMMIT DROP AS SELECT ''::text AS k, 0::numeric AS avg_v, 0::bigint AS n_facts WHERE false;

    EXECUTE 'INSERT INTO res_sift ' || q_edge;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'INSERT INTO res_pg ' || q_edge;
    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM res_sift EXCEPT ALL SELECT * FROM res_pg)
        UNION ALL
        (SELECT * FROM res_pg EXCEPT ALL SELECT * FROM res_sift)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'PARITY FAIL: % differing rows between sift and pg baseline', diff_cnt;
    END IF;

    IF current_setting('server_version_num')::int >= 180000 THEN
        FOR line IN EXECUTE 'EXPLAIN (SIFT, ANALYZE, COSTS OFF) ' || q_aligned LOOP
            plan_aligned := plan_aligned || line || E'\n';
        END LOOP;
        aligned_direct  := COALESCE((regexp_match(plan_aligned, '([0-9]+) direct granules'))[1]::int, 0);
        aligned_scanned := COALESCE((regexp_match(plan_aligned, 'Granules: [0-9]+ considered, ([0-9]+) scanned'))[1]::int, -1);

        IF aligned_direct < 1 OR aligned_scanned <> 0 THEN
            RAISE EXCEPTION 'aligned control failed: direct=%, scanned=%', aligned_direct, aligned_scanned;
        END IF;

        FOR line IN EXECUTE 'EXPLAIN (SIFT, ANALYZE, COSTS OFF) ' || q_edge LOOP
            plan_edge := plan_edge || line || E'\n';
        END LOOP;
        IF plan_edge NOT LIKE '%planned source: by_month%' THEN
            RAISE EXCEPTION 'edge-day pair was not planned from by_month:%', E'\n' || plan_edge;
        END IF;
        edge_direct  := COALESCE((regexp_match(plan_edge, '([0-9]+) direct granules'))[1]::int, 0);
        edge_scanned := COALESCE((regexp_match(plan_edge, 'Granules: [0-9]+ considered, ([0-9]+) scanned'))[1]::int, -1);
        IF edge_direct < 1 OR edge_scanned <> 0 THEN
            RAISE EXCEPTION 'edge-day stitch did not serve from by_month + raw edge span: direct=%, scanned=%\n%', edge_direct, edge_scanned, plan_edge;
        END IF;

        -- Month-only case: dropping by_day must prevent month+day pair selection.
        DROP INDEX by_day;
        FOR line IN EXECUTE 'EXPLAIN (SIFT, ANALYZE, COSTS OFF) ' || q_edge LOOP
            plan_month_only := plan_month_only || line || E'\n';
        END LOOP;
        IF plan_month_only LIKE '%planned source: by_month%' THEN
            RAISE EXCEPTION 'month-only index was erroneously planned as a pair:%', E'\n' || plan_month_only;
        END IF;
    END IF;
END $$;

DROP SCHEMA map_preagg_edge_day_stitch CASCADE;
