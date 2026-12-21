-- A narrower map preagg without a WHERE filter dimension must not win at
-- plan time over a wider map preagg that covers the filter dimension.

\set ON_ERROR_STOP on

DROP SCHEMA IF EXISTS map_preagg_plan_where_dims CASCADE;
CREATE SCHEMA map_preagg_plan_where_dims;
SET search_path = map_preagg_plan_where_dims, public;

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    ent_id int NOT NULL,
    src_id int NOT NULL,
    d date NOT NULL,
    c1 text NOT NULL,
    c2 text NOT NULL,
    deleted_at timestamptz,
    m jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts (id, ent_id, src_id, d, c1, c2, deleted_at, m)
SELECT g::bigint,
       1 + ((g - 1) % 20),
       1 + ((g - 1) % 2),
       DATE '2025-01-01' + (((g - 1) % 365)::int),
       'r' || (1 + ((g - 1) % 3)),
       'u' || (1 + ((g - 1) % 2)),
       NULL,
       jsonb_build_object(
           'k1', 5.0 + ((g % 5)::float8),
           'k2', 4.0 + ((g % 6)::float8)
       )
FROM generate_series(1, 16000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, ent_id, src_id, d, c1, c2, deleted_at, m)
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

CREATE INDEX by_attrs ON facts USING sift_preagg (ent_id, date_trunc('month', d::timestamp), src_id, c1, c2)
WITH (
    base = facts_col,
    unnest = 'm.*',
    measures = 'avg(value), count(distinct id), count(distinct ent_id), buckets(value, 6.0, 8.0), per_fact',
    granularity = granule
) WHERE (deleted_at IS NULL);

ANALYZE facts;

DO $$
DECLARE
    q text := $q$
        SELECT r.key,
               round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
               count(DISTINCT f.id) AS n_facts
        FROM facts f
        CROSS JOIN LATERAL jsonb_each(f.m) r(key, value)
        WHERE f.deleted_at IS NULL
          AND f.c1 = 'r1'
          AND f.d >= DATE '2025-02-01'
          AND f.d <= DATE '2025-09-30'
        GROUP BY 1
    $q$;
    line text;
    plan_txt text := '';
    diff_cnt bigint;
    planned_src text;
    actual_src text;
    direct_grans int;
BEGIN
    CREATE TEMP TABLE res_sift ON COMMIT DROP AS SELECT ''::text AS k, 0::numeric AS avg_v, 0::bigint AS n_facts WHERE false;
    CREATE TEMP TABLE res_pg   ON COMMIT DROP AS SELECT ''::text AS k, 0::numeric AS avg_v, 0::bigint AS n_facts WHERE false;

    EXECUTE 'INSERT INTO res_sift ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'INSERT INTO res_pg ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM res_sift EXCEPT ALL SELECT * FROM res_pg)
        UNION ALL
        (SELECT * FROM res_pg EXCEPT ALL SELECT * FROM res_sift)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity fail: % differing rows between sift and heap', diff_cnt;
    END IF;

    IF current_setting('server_version_num')::int >= 180000 THEN
        FOR line IN EXECUTE 'EXPLAIN (SIFT, ANALYZE, COSTS OFF) ' || q LOOP
            plan_txt := plan_txt || line || E'\n';
        END LOOP;

        planned_src := (regexp_match(plan_txt, 'planned source: ([a-zA-Z0-9_]+)'))[1];
        actual_src  := (regexp_match(plan_txt, 'actual source: ([a-zA-Z0-9_]+)'))[1];
        direct_grans := COALESCE((regexp_match(plan_txt, '([0-9]+) direct granules'))[1]::int, 0);

        IF actual_src IS DISTINCT FROM 'by_attrs' OR direct_grans < 1 THEN
            RAISE EXCEPTION 'unexpected runtime source: actual=%, direct=%', actual_src, direct_grans;
        END IF;

        IF planned_src IS DISTINCT FROM 'by_attrs' THEN
            RAISE EXCEPTION 'planner picked % instead of by_attrs', COALESCE(planned_src, '<none>');
        END IF;

        RAISE NOTICE 'ok: planned=% actual=% direct=% diff=%',
            planned_src, actual_src, direct_grans, diff_cnt;
    END IF;
END $$;

DROP SCHEMA map_preagg_plan_where_dims CASCADE;
