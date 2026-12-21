-- Verify that plain sift_preagg accepts COUNT(DISTINCT) on a cube dimension
-- or declared distinct measure when a star/semi-join is present.
\set ON_ERROR_STOP on

CREATE SCHEMA preagg_star_distinct_t;
SET search_path = preagg_star_distinct_t, public;

CREATE TABLE mem_g (
    ent_id int NOT NULL,
    grp_id int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

INSERT INTO mem_g
SELECT g, 1 + ((g - 1) % 5), NULL
FROM generate_series(1, 200) g;

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    ent_id int NOT NULL,
    src_id int NOT NULL,
    d date NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

INSERT INTO facts (id, ent_id, src_id, d, deleted_at)
SELECT g::bigint,
       1 + ((g - 1) % 200),
       1 + ((g - 1) % 4),
       DATE '2025-01-01' + (((g - 1) % 365)::int),
       NULL
FROM generate_series(1, 16000) g;

CREATE INDEX facts_col ON facts USING sift_col (id, ent_id, src_id, d, deleted_at)
WITH (key_order = 'ent_id, d');

CREATE INDEX by_month ON facts USING sift_preagg (ent_id, date_trunc('month', d::timestamp), src_id)
WITH (
    base = facts_col,
    measures = 'count(*), count(distinct ent_id)',
    granularity = granule
) WHERE (deleted_at IS NULL);

ANALYZE mem_g, facts;

DO $$
DECLARE
    q_ctrl text := $q$
        SELECT f.src_id, count(*) AS n_rows
        FROM facts f
        WHERE f.deleted_at IS NULL
          AND f.d >= DATE '2025-02-01' AND f.d <= DATE '2025-05-31'
          AND f.ent_id IN (SELECT ent_id FROM mem_g WHERE deleted_at IS NULL AND grp_id = 1)
        GROUP BY 1
    $q$;
    q_dist text := $q$
        SELECT f.src_id, count(*) AS n_rows, count(DISTINCT f.ent_id) AS n_ents
        FROM facts f
        WHERE f.deleted_at IS NULL
          AND f.d >= DATE '2025-02-01' AND f.d <= DATE '2025-05-31'
          AND f.ent_id IN (SELECT ent_id FROM mem_g WHERE deleted_at IS NULL AND grp_id = 1)
        GROUP BY 1
    $q$;
    line text;
    plan_ctrl text := '';
    plan_dist text := '';
    ctrl_stored int;
    ctrl_scanned int;
    dist_stored int;
    dist_scanned int;
    diff_cnt bigint;
BEGIN
    CREATE TEMP TABLE res_sift ON COMMIT DROP AS
        SELECT 0::int AS src_id, 0::bigint AS n_rows, 0::bigint AS n_ents WHERE false;
    CREATE TEMP TABLE res_pg ON COMMIT DROP AS
        SELECT 0::int AS src_id, 0::bigint AS n_rows, 0::bigint AS n_ents WHERE false;

    EXECUTE 'INSERT INTO res_sift ' || q_dist;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'INSERT INTO res_pg ' || q_dist;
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
        FOR line IN EXECUTE 'EXPLAIN (SIFT, ANALYZE, COSTS OFF) ' || q_ctrl LOOP
            plan_ctrl := plan_ctrl || line || E'\n';
        END LOOP;
        ctrl_stored  := COALESCE((regexp_match(plan_ctrl, '([0-9]+) answered from stored aggregates'))[1]::int, 0);
        ctrl_scanned := COALESCE((regexp_match(plan_ctrl, 'Granules: [0-9]+ considered, ([0-9]+) scanned'))[1]::int, -1);

        IF ctrl_stored < 1 OR ctrl_scanned <> 0 THEN
            RAISE EXCEPTION 'ctrl did not use stored preagg (stored=%, scanned=%)', ctrl_stored, ctrl_scanned;
        END IF;

        FOR line IN EXECUTE 'EXPLAIN (SIFT, ANALYZE, COSTS OFF) ' || q_dist LOOP
            plan_dist := plan_dist || line || E'\n';
        END LOOP;
        dist_stored  := COALESCE((regexp_match(plan_dist, '([0-9]+) answered from stored aggregates'))[1]::int, 0);
        dist_scanned := COALESCE((regexp_match(plan_dist, 'Granules: [0-9]+ considered, ([0-9]+) scanned'))[1]::int, -1);

        IF dist_stored < ctrl_stored OR dist_scanned <> 0 THEN
            RAISE EXCEPTION 'dist did not use stored preagg (dist_stored=%, dist_scanned=% vs ctrl_stored=%, ctrl_scanned=%)',
                dist_stored, dist_scanned, ctrl_stored, ctrl_scanned;
        END IF;
    END IF;

    RAISE NOTICE 'ok: stored=% scanned=% diff=%', dist_stored, dist_scanned, diff_cnt;
END $$;

DROP SCHEMA preagg_star_distinct_t CASCADE;
