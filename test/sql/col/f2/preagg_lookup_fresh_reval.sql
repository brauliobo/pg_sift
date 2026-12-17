-- Query-time list_lookup freshness revalidation:
-- 1. Unrelated column update on a WHERE-filtered lookup table stays unaffected
--    (0 lookup index+table blocks fetched, stored preagg used, exact PG parity).
-- 2. Unmapped rule insert uses bounded dirty-view + rdep pruning (<= 64 lookup
--    blocks fetched instead of live-probing all stored keys, exact PG parity).
-- 3. Affecting updates to a WHERE column or output column still revalidate and
--    preserve exact PG parity.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '96MB';

CREATE TEMP TABLE dim_entity (
    id int PRIMARY KEY,
    kind text NOT NULL
);
INSERT INTO dim_entity
SELECT i, 'k' || (i % 4)
FROM generate_series(1, 32) i;
CREATE INDEX dim_entity_col ON dim_entity USING sift_col (id, kind) WITH (track_changes = id);

CREATE TEMP TABLE dim_rules (
    id int PRIMARY KEY,
    flags int[],
    kind text NOT NULL,
    tag text NOT NULL,
    code text NOT NULL,
    label text,
    band text,
    note text
);
INSERT INTO dim_rules
SELECT
    i,
    NULL::int[],
    'k' || (i % 4),
    't' || ((i / 4) % 32),
    'c' || ((i / 128) % 64),
    'lbl' || ((i / 4) % 6),
    'bnd' || ((i / 128) % 8),
    'init'
FROM generate_series(1, 8192) i;
CREATE UNIQUE INDEX dim_rules_expr_uniq
    ON dim_rules (COALESCE(flags, '{}'::int[]), kind, tag, code);
CREATE INDEX dim_rules_journal
    ON dim_rules USING sift_col (id) WITH (track_changes = id);

CREATE TEMP TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    event_date date NOT NULL,
    inactive timestamp,
    doc jsonb NOT NULL
);
INSERT INTO facts
SELECT
    i,
    1 + (i % 32),
    date '2025-07-01' + ((i * 3) % 62),
    NULL,
    jsonb_build_object(
        'items',
        jsonb_build_array(
            jsonb_build_object(
                'tag', 't' || (i % 32),
                'code', 'c' || ((i * 5) % 64),
                'flag', CASE WHEN i % 3 = 0 THEN 'a' WHEN i % 3 = 1 THEN 'b' ELSE 'c' END,
                'val', (5 + (i % 6))::float8
            ),
            jsonb_build_object(
                'tag', 't' || ((i + 7) % 32),
                'code', 'c' || (((i + 11) * 5) % 64),
                'flag', CASE WHEN i % 2 = 0 THEN 'a' ELSE 'b' END,
                'val', (4 + ((i + 2) % 7))::float8
            )
        )
    ) || CASE WHEN i % 4096 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb
FROM generate_series(1, 8192) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, inactive, doc)
    WITH (
        key_order = 'entity_id, event_date',
        paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}'
    );

CREATE INDEX facts_items_lbl_preagg ON facts
    USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
    WITH (
        base = facts_col,
        unnest = 'doc.items',
        dims = label,
        measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
        element_enum = flag,
        list_lookup = 'entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label, band) where COALESCE(flags, ''{}''::int[]) = ''{}''::int[] AND label IS NOT NULL bypass doc.fixed',
        granularity = part
    ) WHERE inactive IS NULL;

VACUUM (FREEZE, ANALYZE) dim_entity, dim_rules, facts;

CREATE FUNCTION pg_temp.target_sql() RETURNS text LANGUAGE sql IMMUTABLE AS $fn$
SELECT $q$
    WITH ents AS MATERIALIZED (
        SELECT id, kind FROM dim_entity WHERE id <= 16
    ),
    base AS NOT MATERIALIZED (
        SELECT f.id, f.entity_id, f.doc, e.kind, 'p1'::text AS win
        FROM facts f JOIN ents e ON e.id = f.entity_id
        WHERE f.inactive IS NULL AND f.event_date BETWEEN '2025-08-01' AND '2025-08-31'
        UNION ALL
        SELECT f.id, f.entity_id, f.doc, e.kind, 'p0'::text AS win
        FROM facts f JOIN ents e ON e.id = f.entity_id
        WHERE f.inactive IS NULL AND f.event_date BETWEEN '2025-07-01' AND '2025-07-31'
    ),
    mapped AS NOT MATERIALIZED (
        SELECT b.id, b.entity_id, b.win,
               CASE WHEN jsonb_exists(b.doc, 'fixed') THEN it.tag ELSE r.label END AS label,
               it.flag, it.val
        FROM base b
        CROSS JOIN LATERAL (
            SELECT tag, code, flag, val
            FROM jsonb_to_recordset(b.doc['items']) AS it(tag text, code text, flag text, val float8)
            WHERE val IS NOT NULL
        ) it
        LEFT JOIN LATERAL (
            SELECT label FROM dim_rules
            WHERE COALESCE(flags, '{}'::int[]) = '{}'::int[]
              AND label IS NOT NULL
              AND kind = b.kind AND tag = it.tag AND code = it.code
              AND NOT jsonb_exists(b.doc, 'fixed')
            LIMIT 1
        ) r ON true
    ),
    inner_agg AS (
        SELECT id, entity_id, win, label,
               avg(val) AS score,
               count(id) FILTER (WHERE flag = 'a') AS a_cnt,
               count(id) FILTER (WHERE flag = 'b') AS b_cnt,
               count(id) FILTER (WHERE flag = 'c') AS c_cnt,
               count(id) AS item_cnt
        FROM mapped WHERE label IS NOT NULL
        GROUP BY id, entity_id, win, label
    )
    SELECT win, label,
           round(avg(score)::numeric, 6) AS avg_score,
           sum(a_cnt)::bigint AS a_cnt,
           sum(b_cnt)::bigint AS b_cnt,
           sum(c_cnt)::bigint AS c_cnt,
           sum(item_cnt)::bigint AS item_cnt,
           count(DISTINCT id) AS fact_cnt,
           count(DISTINCT entity_id) AS ent_cnt,
           count(DISTINCT id) FILTER (WHERE score >= 8.0) AS hi_cnt,
           count(DISTINCT id) FILTER (WHERE score <= 6.0) AS lo_cnt
    FROM inner_agg
    GROUP BY win, label
$q$;
$fn$;

CREATE TEMP TABLE checks (
    stage text PRIMARY KEY,
    nrows int,
    diff int,
    sto_arms int,
    rule_blks bigint
);

CREATE PROCEDURE pg_temp.check_stage(p_stage text) LANGUAGE plpgsql AS $$
DECLARE
    idx_oid regclass := 'dim_rules_expr_uniq'::regclass;
    tbl_oid regclass := 'dim_rules'::regclass;
    i0 bigint; i1 bigint; t0 bigint; t1 bigint;
    j jsonb;
    sto_arms int;
    d int;
    nr int;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE ref_out AS ' || pg_temp.target_sql();

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || pg_temp.target_sql() INTO j;
    i0 := pg_stat_get_xact_blocks_fetched(idx_oid);
    t0 := pg_stat_get_xact_blocks_fetched(tbl_oid);
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE sift_out AS ' || pg_temp.target_sql() INTO j;
    i1 := pg_stat_get_xact_blocks_fetched(idx_oid);
    t1 := pg_stat_get_xact_blocks_fetched(tbl_oid);

    SELECT count(*) INTO nr FROM sift_out;
    SELECT count(*) INTO d FROM (
        (TABLE ref_out EXCEPT ALL TABLE sift_out)
        UNION ALL
        (TABLE sift_out EXCEPT ALL TABLE ref_out)
    ) x;

    WITH RECURSIVE nodes(n) AS (
        SELECT j->0->'Plan'
        UNION ALL
        SELECT elem FROM nodes, LATERAL jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT COALESCE(MAX((n->>'Stored Preaggregate Arms')::int), 0)
    INTO sto_arms
    FROM nodes WHERE n->>'Custom Plan Provider' = 'Sift Two-Level Aggregate';

    INSERT INTO checks VALUES (p_stage, nr, d, sto_arms, (i1 - i0) + (t1 - t0));
    DROP TABLE ref_out, sift_out;
END $$;

-- 0. Clean baseline.
CALL pg_temp.check_stage('clean');

-- 1. Unrelated column update (note is not in lookup keys, outputs, or WHERE).
UPDATE dim_rules SET note = 'touched' WHERE id = 1;
CALL pg_temp.check_stage('unrelated_col_update');

-- 2. Unmapped rule insert (excluded by WHERE, not referenced by any granule).
INSERT INTO dim_rules (id, flags, kind, tag, code, label, band, note)
VALUES (99999, NULL, 'k0', 't_new', 'c_new', NULL, NULL, 'unmapped');
CALL pg_temp.check_stage('unmapped_insert');

-- 3. Affecting WHERE-column update on a referenced rule must revalidate.
UPDATE dim_rules SET flags = ARRAY[1] WHERE kind = 'k1' AND tag = 't1' AND code = 'c5';
CALL pg_temp.check_stage('affecting_where_update');

-- 4. Affecting output-column update on a referenced rule must revalidate.
UPDATE dim_rules SET label = 'lbl_changed' WHERE kind = 'k2' AND tag = 't2' AND code = 'c10';
CALL pg_temp.check_stage('affecting_out_update');

SELECT stage,
       nrows > 0 AS non_empty,
       diff = 0 AS parity_ok,
       sto_arms >= 1 AS sto_arms_ok,
       CASE stage
           WHEN 'clean' THEN rule_blks = 0
           WHEN 'unrelated_col_update' THEN rule_blks = 0
           WHEN 'unmapped_insert' THEN rule_blks <= 64
           ELSE true
       END AS blks_ok
FROM checks
ORDER BY CASE stage
    WHEN 'clean' THEN 0
    WHEN 'unrelated_col_update' THEN 1
    WHEN 'unmapped_insert' THEN 2
    WHEN 'affecting_where_update' THEN 3
    ELSE 4
END;

DROP PROCEDURE pg_temp.check_stage(text);
DROP FUNCTION pg_temp.target_sql();
DROP TABLE checks, facts, dim_rules, dim_entity;
