-- Selective leading-key map preagg must be chosen at plan time when
-- family_meta is priced with prune_share rather than full unpruned cells.

\set ON_ERROR_STOP on

DROP SCHEMA IF EXISTS map_preagg_cost_prune CASCADE;
CREATE SCHEMA map_preagg_cost_prune;
SET search_path = map_preagg_cost_prune, public;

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
       1 + ((g - 1) % 20),
       1 + ((g - 1) % 4),
       DATE '2025-01-01' + (((g - 1) % 30)::int),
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
    q text := $q$
        SELECT r.key,
               round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
               count(DISTINCT f.id) AS n_facts
        FROM facts f
        CROSS JOIN LATERAL jsonb_each(f.m) r(key, value)
        WHERE f.deleted_at IS NULL
          AND f.ent_id IN (1, 2)
        GROUP BY 1
    $q$;
    plan_txt text;
    diff_cnt bigint;
    planned_src text;
    actual_src text;
    direct_grans int;
    scanned_grans int;
    cost_refused boolean;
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
        plan_txt := '';
        FOR planned_src IN EXECUTE 'EXPLAIN (SIFT, ANALYZE, COSTS OFF) ' || q LOOP
            plan_txt := plan_txt || planned_src || E'\n';
        END LOOP;

        planned_src := (regexp_match(plan_txt, 'planned source: ([a-zA-Z0-9_]+)'))[1];
        actual_src  := (regexp_match(plan_txt, 'actual source: ([a-zA-Z0-9_]+)'))[1];
        direct_grans := COALESCE((regexp_match(plan_txt, '([0-9]+) direct granules'))[1]::int, 0);
        scanned_grans := COALESCE((regexp_match(plan_txt, 'Granules: [0-9]+ considered, ([0-9]+) scanned'))[1]::int, -1);
        cost_refused := plan_txt ~ 'Sift Refusal: Preaggregate by_day .* \[cost\]';

        IF actual_src IS DISTINCT FROM 'by_day' OR direct_grans < 1 OR scanned_grans <> 0 THEN
            RAISE EXCEPTION 'unexpected runtime coverage: actual=%, direct=%, scanned=%',
                actual_src, direct_grans, scanned_grans;
        END IF;

        IF planned_src IS DISTINCT FROM 'by_day' OR cost_refused THEN
            RAISE EXCEPTION 'planner refused selective map preagg: planned=%, cost_refused=%',
                COALESCE(planned_src, '<none>'), cost_refused;
        END IF;
    END IF;

    RAISE NOTICE 'ok: diff=%', diff_cnt;
END $$;

-- High-cardinality composite key (ent_id, d) with direct WHERE on both keys:
-- without a lookup join, cell_prune_share must still reflect base-table
-- selectivity rather than stopping at the one-granule scan_share floor.
CREATE TABLE facts_wide (
    id bigint PRIMARY KEY,
    ent_id int NOT NULL,
    src_id int NOT NULL,
    d date NOT NULL,
    deleted_at timestamptz,
    m jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts_wide (id, ent_id, src_id, d, deleted_at, m)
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

CREATE INDEX facts_wide_col ON facts_wide USING sift_col (id, ent_id, src_id, d, deleted_at, m)
WITH (
    key_order = 'ent_id, d',
    paths = 'm.* float8'
);

CREATE INDEX by_day_wide ON facts_wide USING sift_preagg (ent_id, d, src_id)
WITH (
    base = facts_wide_col,
    unnest = 'm.*',
    measures = 'avg(value), count(distinct id), count(distinct ent_id), buckets(value, 6.0, 8.0), per_fact',
    granularity = granule
) WHERE (deleted_at IS NULL);

ANALYZE facts_wide;

DO $$
DECLARE
    q text := $q$
        SELECT r.key,
               round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
               count(DISTINCT f.id) AS n_facts
        FROM facts_wide f
        CROSS JOIN LATERAL jsonb_each(f.m) r(key, value)
        WHERE f.deleted_at IS NULL
          AND f.ent_id IN (1, 2)
          AND f.d >= DATE '2025-03-10'
          AND f.d <= DATE '2025-04-05'
        GROUP BY 1
    $q$;
    plan_txt text;
    diff_cnt bigint;
    planned_src text;
    actual_src text;
    direct_grans int;
    scanned_grans int;
    cost_refused boolean;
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
        RAISE EXCEPTION 'wide parity fail: % differing rows between sift and heap', diff_cnt;
    END IF;

    IF current_setting('server_version_num')::int >= 180000 THEN
        PERFORM set_config('sift.explain_refusals', 'on', true);
        plan_txt := '';
        FOR planned_src IN EXECUTE 'EXPLAIN (SIFT, ANALYZE, COSTS OFF) ' || q LOOP
            plan_txt := plan_txt || planned_src || E'\n';
        END LOOP;

        planned_src := (regexp_match(plan_txt, 'planned source: ([a-zA-Z0-9_]+)'))[1];
        actual_src  := (regexp_match(plan_txt, 'actual source: ([a-zA-Z0-9_]+)'))[1];
        direct_grans := COALESCE((regexp_match(plan_txt, '([0-9]+) direct granules'))[1]::int, 0);
        scanned_grans := COALESCE((regexp_match(plan_txt, 'Granules: [0-9]+ considered, ([0-9]+) scanned'))[1]::int, -1);
        cost_refused := plan_txt ~ 'Sift Refusal: Preaggregate by_day_wide .* \[cost\]';

        IF actual_src IS DISTINCT FROM 'by_day_wide' OR direct_grans < 1 OR scanned_grans <> 0 THEN
            RAISE EXCEPTION 'unexpected wide runtime coverage: actual=%, direct=%, scanned=%',
                actual_src, direct_grans, scanned_grans;
        END IF;

        IF planned_src IS DISTINCT FROM 'by_day_wide' OR cost_refused THEN
            RAISE EXCEPTION 'planner refused selective composite map preagg: planned=%, cost_refused=%',
                COALESCE(planned_src, '<none>'), cost_refused;
        END IF;
    END IF;

    RAISE NOTICE 'ok_wide: diff=%', diff_cnt;
END $$;

DROP SCHEMA map_preagg_cost_prune CASCADE;
