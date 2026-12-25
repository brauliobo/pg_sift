\set ON_ERROR_STOP 1
\pset pager off

-- When a scoped map-unnest query binds a sift_preagg, sift_agg_price_preagg()
-- scales startup_cost by (rows / scan_rows) and must scale the returned
-- aggregate input rows by the same factor so sift_agg_aggs_row_cost() does
-- not charge full raw-row distinct and expression costs on top of the preagg.

CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';

CREATE TABLE ents (
    id int PRIMARY KEY,
    tag text NOT NULL,
    attr text NOT NULL
);
INSERT INTO ents
SELECT g, 't' || (g % 5), 'a' || (g % 12)
FROM generate_series(1, 60) g;

CREATE TABLE mem1 (
    entity_id int NOT NULL,
    scope_id int NOT NULL,
    deleted_at timestamp
);
INSERT INTO mem1
SELECT g, 1 + (g % 6), NULL
FROM generate_series(1, 60) g;
CREATE INDEX mem1_active_idx ON mem1 (scope_id, entity_id) WHERE deleted_at IS NULL;

CREATE TABLE maps (
    dim_a int NOT NULL,
    raw_key text NOT NULL,
    out_k1 text NOT NULL,
    out_k2 text
);
INSERT INTO maps VALUES
    (1, 'm_a', 'k1_a', NULL),
    (1, 'm_b', 'k1_b', 'k2_1'),
    (2, 'm_a', 'k1_a', NULL),
    (2, 'm_c', 'k1_c', 'k2_2');

CREATE TABLE facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    dim_a int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamp,
    doc jsonb NOT NULL
);

INSERT INTO facts
SELECT
    (e - 1) * 2000 + n AS id,
    e AS entity_id,
    1 + ((e + n) % 2) AS dim_a,
    DATE '2021-01-01' + (((n - 1) * 1825) / 2000) AS ts,
    NULL,
    jsonb_build_object(
        'm_a', 5.0 + ((e + n) % 6),
        'm_b', 4.0 + ((e * 3 + n) % 7),
        'm_c', 6.0 + ((e + n * 2) % 5)
    ) AS doc
FROM generate_series(1, 60) e
CROSS JOIN generate_series(1, 2000) n;

CREATE INDEX facts_ent_idx ON facts (entity_id);
SET client_min_messages = warning;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, dim_a, ts, deleted_at, doc)
    WITH (key_order='entity_id, ts', paths='doc.* float8', preagg=basic);
RESET client_min_messages;
CREATE INDEX preagg_month ON facts USING sift_preagg
    (entity_id, date_trunc('month', ts::timestamp), dim_a)
    WITH (
        base=facts_col,
        unnest='doc.*',
        measures='avg(value), count(distinct id), count(distinct entity_id), buckets(value, 6.0, 8.0), per_fact',
        granularity=granule
    ) WHERE deleted_at IS NULL;

ANALYZE ents;
ANALYZE mem1;
ANALYZE maps;
ANALYZE facts;

DO $$
DECLARE
    q_direct text := $q$
        WITH picked AS MATERIALIZED (
            SELECT id, attr FROM ents
            WHERE id IN (SELECT entity_id FROM mem1 WHERE deleted_at IS NULL AND scope_id = 1)
        ),
        u AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, f.dim_a, f.doc, 'p1'::text AS per, p.attr
            FROM facts f JOIN picked p ON p.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= DATE '2025-08-01' AND f.ts <= DATE '2025-08-31'
            UNION ALL
            SELECT f.id, f.entity_id, f.dim_a, f.doc, 'p0'::text AS per, p.attr
            FROM facts f JOIN picked p ON p.id = f.entity_id
            WHERE f.deleted_at IS NULL AND f.ts >= DATE '2024-08-01' AND f.ts <= DATE '2024-08-31'
        )
        SELECT
            coalesce(m.out_k1, split_part(e.key, '_', 1)) AS k1,
            CASE WHEN m.out_k1 IS NOT NULL THEN nullif(m.out_k2, '') ELSE nullif(split_part(e.key, '_', 2), '') END AS k2,
            u.per,
            u.attr,
            round(avg((e.value #>> '{}')::float8)::numeric, 6) AS avg_v,
            count(DISTINCT u.id) AS cnt_id,
            count(DISTINCT u.entity_id) AS cnt_ent,
            count(DISTINCT u.id) FILTER (WHERE (e.value #>> '{}')::float8 >= 8.0) AS b_hi,
            count(DISTINCT u.id) FILTER (WHERE (e.value #>> '{}')::float8 < 6.0) AS b_lo,
            count(DISTINCT u.id) FILTER (WHERE (e.value #>> '{}')::float8 > 6.0 AND (e.value #>> '{}')::float8 < 8.0) AS b_mid,
            count(DISTINCT u.id) FILTER (WHERE (e.value #>> '{}')::float8 <= 6.0) AS b_le
        FROM u
        CROSS JOIN LATERAL jsonb_each(u.doc) e(key, value)
        LEFT JOIN maps m ON m.dim_a = u.dim_a AND m.raw_key = e.key
        GROUP BY 1, 2, 3, 4
    $q$;
    plan_json jsonb;
    agg_node jsonb;
    startup_c double precision;
    total_c double precision;
    run_c double precision;
    est_rows double precision;
    derived_idx text;
    diff_cnt int;
BEGIN
    CREATE TEMP TABLE r_on AS SELECT ''::text AS row_j WHERE false;
    CREATE TEMP TABLE r_off AS SELECT ''::text AS row_j WHERE false;

    EXECUTE 'INSERT INTO r_on SELECT to_jsonb(t)::text FROM (' || q_direct || ') t';
    PERFORM set_config('sift.enable_agg', 'off', true);
    PERFORM set_config('sift.enable_scan', 'off', true);
    PERFORM set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'INSERT INTO r_off SELECT to_jsonb(t)::text FROM (' || q_direct || ') t';
    PERFORM set_config('sift.enable_agg', 'on', true);
    PERFORM set_config('sift.enable_scan', 'on', true);
    PERFORM set_config('sift.enable_col_scan', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT row_j FROM r_on EXCEPT ALL SELECT row_j FROM r_off)
        UNION ALL
        (SELECT row_j FROM r_off EXCEPT ALL SELECT row_j FROM r_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'PARITY MISMATCH: % differing rows', diff_cnt;
    END IF;
    RAISE NOTICE 'parity_ok: on=% off=%', (SELECT count(*) FROM r_on), (SELECT count(*) FROM r_off);

    PERFORM set_config('enable_nestloop', 'off', true);
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q_direct INTO plan_json;
    PERFORM set_config('enable_nestloop', 'on', true);

    WITH RECURSIVE nodes(n) AS (
        SELECT plan_json->0->'Plan'
        UNION ALL
        SELECT elem
        FROM nodes, LATERAL jsonb_array_elements(coalesce(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT n INTO agg_node
    FROM nodes
    WHERE n->>'Node Type' = 'Custom Scan' AND n->>'Custom Plan Provider' = 'Sift Aggregate'
    LIMIT 1;

    IF agg_node IS NULL THEN
        RAISE EXCEPTION 'Expected Sift Aggregate node when enable_nestloop=off';
    END IF;

    startup_c := (agg_node->>'Startup Cost')::double precision;
    total_c := (agg_node->>'Total Cost')::double precision;
    run_c := total_c - startup_c;
    est_rows := (agg_node->>'Plan Rows')::double precision;
    derived_idx := agg_node->>'Derived Index';

    IF derived_idx IS DISTINCT FROM 'preagg_month' THEN
        RAISE EXCEPTION 'Expected Derived Index preagg_month, got %', coalesce(derived_idx, 'NONE');
    END IF;

    IF run_c <= 0 THEN
        RAISE EXCEPTION 'Expected positive run_cost for Sift Aggregate, got %', round(run_c::numeric, 2);
    END IF;

    -- Compare against the same query on the same analyzed table without preagg_month.
    DROP INDEX preagg_month;
    PERFORM set_config('enable_nestloop', 'off', true);
    EXECUTE 'EXPLAIN (FORMAT JSON) ' || q_direct INTO plan_json;
    PERFORM set_config('enable_nestloop', 'on', true);

    WITH RECURSIVE nodes(n) AS (
        SELECT plan_json->0->'Plan'
        UNION ALL
        SELECT elem
        FROM nodes, LATERAL jsonb_array_elements(coalesce(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT (n->>'Total Cost')::double precision - (n->>'Startup Cost')::double precision
    INTO total_c
    FROM nodes
    WHERE n->>'Node Type' = 'Custom Scan' AND n->>'Custom Plan Provider' = 'Sift Aggregate'
    LIMIT 1;

    IF total_c IS NULL THEN
        RAISE EXCEPTION 'Expected raw Sift Aggregate node after dropping preagg_month';
    END IF;

    IF run_c >= total_c THEN
        RAISE EXCEPTION 'preagg run_cost=% must be strictly less than raw run_cost=% (plan_rows=%, derived_idx=%)',
            round(run_c::numeric, 2), round(total_c::numeric, 2), round(est_rows::numeric, 1), derived_idx;
    END IF;

    RAISE NOTICE 'preagg_cost_ok: derived_idx=%', derived_idx;
END $$;

DROP TABLE facts, maps, mem1, ents;
DROP EXTENSION pg_sift;
