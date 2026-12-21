-- Verify that plain sift_preagg accepts month-aligned SAGG_J_RANGE_SMALL
-- (e.g. 2-period UNION ALL bucket collapse) when folded over the month dim.
\set ON_ERROR_STOP on

CREATE SCHEMA preagg_star_range_t;
SET search_path = preagg_star_range_t, public;

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    ent_id int NOT NULL,
    src_id int NOT NULL,
    d date NOT NULL,
    rating numeric(4,2),
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

INSERT INTO facts (id, ent_id, src_id, d, rating, deleted_at)
SELECT g::bigint,
       1 + ((g - 1) % 200),
       1 + ((g - 1) % 4),
       DATE '2025-01-01' + (((g - 1) % 365)::int),
       round((1.0 + ((g * 37) % 41) / 10.0)::numeric, 2),
       NULL
FROM generate_series(1, 16000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, ent_id, src_id, d, rating, deleted_at)
WITH (key_order = 'ent_id, d');

CREATE INDEX by_month ON facts USING sift_preagg (ent_id, date_trunc('month', d::timestamp), src_id)
WITH (
    base = facts_col,
    measures = 'count(*), sum(rating), count(rating)',
    granularity = granule
) WHERE (deleted_at IS NULL);

ANALYZE facts;

DO $$
DECLARE
    q_range text := $q$
        WITH base AS (
            SELECT ent_id, src_id, d, 'cur'::text AS period
            FROM facts
            WHERE deleted_at IS NULL AND d >= DATE '2025-02-01' AND d <= DATE '2025-05-31'
            UNION ALL
            SELECT ent_id, src_id, d, 'prev'::text AS period
            FROM facts
            WHERE deleted_at IS NULL AND d >= DATE '2025-06-01' AND d <= DATE '2025-09-30'
        )
        SELECT src_id, period, count(*) AS n_rows
        FROM base
        GROUP BY 1, 2
    $q$;
    line text;
    plan_range text := '';
    rng_stored int;
    rng_scanned int;
    diff_cnt bigint;
BEGIN
    CREATE TEMP TABLE res_sift ON COMMIT DROP AS
        SELECT 0::int AS src_id, ''::text AS period, 0::bigint AS n_rows WHERE false;
    CREATE TEMP TABLE res_pg ON COMMIT DROP AS
        SELECT 0::int AS src_id, ''::text AS period, 0::bigint AS n_rows WHERE false;

    EXECUTE 'INSERT INTO res_sift ' || q_range;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'INSERT INTO res_pg ' || q_range;
    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM res_sift EXCEPT ALL SELECT * FROM res_pg)
        UNION ALL
        (SELECT * FROM res_pg EXCEPT ALL SELECT * FROM res_sift)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'PARITY FAIL: % differing rows', diff_cnt;
    END IF;

    IF current_setting('server_version_num')::int >= 180000 THEN
        FOR line IN EXECUTE 'EXPLAIN (SIFT, ANALYZE, COSTS OFF) ' || q_range LOOP
            plan_range := plan_range || line || E'\n';
        END LOOP;
        rng_stored  := COALESCE((regexp_match(plan_range, '([0-9]+) answered from stored aggregates'))[1]::int, 0);
        rng_scanned := COALESCE((regexp_match(plan_range, 'Granules: [0-9]+ considered, ([0-9]+) scanned'))[1]::int, -1);

        IF rng_stored < 1 OR rng_scanned <> 0 THEN
            RAISE EXCEPTION 'range union did not use stored preagg (stored=%, scanned=%)', rng_stored, rng_scanned;
        END IF;
    END IF;

    RAISE NOTICE 'ok: stored=% scanned=% diff=%', rng_stored, rng_scanned, diff_cnt;
END $$;

DROP SCHEMA preagg_star_range_t CASCADE;
