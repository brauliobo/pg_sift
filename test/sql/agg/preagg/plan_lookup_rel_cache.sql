-- Lookup relation OID and preagg candidate descriptor caching in preagg_plan.c.
-- Verifies bounded query-tree walks across multiple list_lookup sift_preagg
-- indexes and multi-arm plans, plus zero cross-statement staleness when a
-- lookup relation is replaced or shadowed between statements.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '64MB';

CREATE SCHEMA plan_lookup_rel_cache;
CREATE SCHEMA plan_lookup_rel_cache_alt;
SET search_path = plan_lookup_rel_cache, public;

CREATE FUNCTION pg_temp.lookup_plan_stats(
    reset bool DEFAULT false,
    OUT lookup_rel_walks int8,
    OUT lookup_rel_nodes int8,
    OUT lookup_rel_hits int8,
    OUT cand_loads int8,
    OUT cand_hits int8
) RETURNS record AS 'pg_sift', 'sift_test_preagg_lookup_plan_stats' LANGUAGE C STRICT;

CREATE TABLE dim_entity (
    id int PRIMARY KEY,
    kind text NOT NULL
);
INSERT INTO dim_entity
SELECT i, 'k' || (i % 4)
FROM generate_series(1, 64) i;
CREATE INDEX dim_entity_col ON dim_entity USING sift_col (id, kind) WITH (track_changes = id);

CREATE TABLE dim_rules (
    id int PRIMARY KEY,
    kind text NOT NULL,
    tag text NOT NULL,
    code text NOT NULL,
    label text,
    band text
);
INSERT INTO dim_rules
SELECT i, 'k' || (i % 4), 't' || ((i / 4) % 8), 'c' || ((i / 32) % 8),
       'lbl' || ((i / 4) % 4), 'bnd' || ((i / 32) % 4)
FROM generate_series(0, 255) i;
CREATE UNIQUE INDEX dim_rules_key ON dim_rules (kind, tag, code);
CREATE INDEX dim_rules_col ON dim_rules USING sift_col (id) WITH (track_changes = id);

CREATE TABLE dim_other (
    id int PRIMARY KEY,
    kind text NOT NULL,
    tag text NOT NULL,
    code text NOT NULL,
    label text
);
INSERT INTO dim_other
SELECT i, 'k' || (i % 4), 't' || ((i / 4) % 4), 'c' || ((i / 16) % 4), 'other' || (i % 4)
FROM generate_series(0, 63) i;
CREATE UNIQUE INDEX dim_other_key ON dim_other (kind, tag, code);
CREATE INDEX dim_other_col ON dim_other USING sift_col (id) WITH (track_changes = id);

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    event_date date NOT NULL,
    inactive timestamp,
    doc jsonb NOT NULL
);
INSERT INTO facts
SELECT
    i,
    1 + (i % 64),
    date '2025-05-01' + ((i * 3) % 90),
    NULL,
    jsonb_build_object(
        'items',
        jsonb_build_array(
            jsonb_build_object('tag', 't' || (i % 8), 'code', 'c' || ((i + 1) % 8),
                               'flag', CASE WHEN i % 2 = 0 THEN 'x' ELSE 'y' END, 'val', (i % 10)::float8),
            jsonb_build_object('tag', 't' || ((i + 2) % 8), 'code', 'c' || ((i + 3) % 8),
                               'flag', CASE WHEN i % 3 = 0 THEN 'x' ELSE 'z' END, 'val', ((i + 4) % 10)::float8)
        )
    )
FROM generate_series(1, 512) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, inactive, doc)
WITH (
    key_order = 'entity_id, event_date',
    paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}',
    preagg = 'off'
);

CREATE INDEX facts_lbl_preagg ON facts
    USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
WITH (
    base = facts_col,
    unnest = 'doc.items',
    dims = label,
    measures = 'avg(val), count(val), per_fact',
    element_enum = flag,
    list_lookup = 'entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label, band) where label IS NOT NULL bypass doc.fixed',
    granularity = part
) WHERE inactive IS NULL;

CREATE INDEX facts_pair_preagg ON facts
    USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
WITH (
    base = facts_col,
    unnest = 'doc.items',
    dims = 'label, band',
    measures = 'avg(val), count(val), per_fact',
    element_enum = flag,
    list_lookup = 'entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label, band) where label IS NOT NULL bypass doc.fixed',
    granularity = part
) WHERE inactive IS NULL;

CREATE INDEX facts_band_preagg ON facts
    USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
WITH (
    base = facts_col,
    unnest = 'doc.items',
    dims = band,
    measures = 'avg(val), count(val), per_fact',
    element_enum = flag,
    list_lookup = 'entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label, band) where label IS NOT NULL bypass doc.fixed',
    granularity = part
) WHERE inactive IS NULL;

CREATE INDEX facts_other_preagg ON facts
    USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
WITH (
    base = facts_col,
    unnest = 'doc.items',
    dims = label,
    measures = 'avg(val), count(val), per_fact',
    element_enum = flag,
    list_lookup = 'entity_id -> dim_entity(id, kind) | dim_other(kind, tag=tag, code=code) -> (label) where label IS NOT NULL bypass doc.fixed',
    granularity = part
) WHERE inactive IS NULL;

VACUUM (ANALYZE) dim_entity, dim_rules, dim_other, facts;

CREATE FUNCTION pg_temp.target_sql() RETURNS text LANGUAGE sql IMMUTABLE AS $fn$
SELECT $q$
WITH expanded AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id,
           CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.label END AS label,
           CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.code ELSE r.band END AS band,
           i.flag, i.val
    FROM facts f
    JOIN dim_entity e ON e.id = f.entity_id
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS i(tag text, code text, flag text, val float8)
    LEFT JOIN LATERAL (
        SELECT m.label, m.band
        FROM dim_rules m
        WHERE m.label IS NOT NULL
          AND m.kind = e.kind
          AND m.tag = i.tag
          AND m.code = i.code
          AND NOT jsonb_exists(f.doc, 'fixed')
        LIMIT 1
    ) r ON true
    WHERE f.inactive IS NULL
      AND f.event_date BETWEEN date '2025-05-01' AND date '2025-07-31'
      AND i.val IS NOT NULL
),
cells AS (
    SELECT id, entity_id, label, band, avg(val) AS v,
           count(id) FILTER (WHERE flag = 'x') AS x,
           count(id) AS n
    FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4
    UNION ALL
    SELECT id, entity_id, label, NULL::text, avg(val),
           count(id) FILTER (WHERE flag = 'x'),
           count(id)
    FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3
)
SELECT label, band,
       round(avg(v)::numeric, 6) AS avg_v,
       sum(x) AS sx, sum(n) AS sn,
       count(DISTINCT id) AS nf
FROM cells
GROUP BY 1, 2
ORDER BY 1 NULLS LAST, 2 NULLS LAST
$q$;
$fn$;

CREATE PROCEDURE pg_temp.check_parity(stage text) LANGUAGE plpgsql AS $$
DECLARE
    q text := pg_temp.target_sql();
    j jsonb;
    diff_ab bigint;
    diff_ba bigint;
    nrows bigint;
BEGIN
    DROP TABLE IF EXISTS pg_temp.res_sift;
    DROP TABLE IF EXISTS pg_temp.res_pg;
    EXECUTE 'CREATE TEMP TABLE res_sift AS ' || q;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
    IF jsonb_path_exists(j, 'strict $.** ? (@."Node Type" == "Custom Scan")') THEN
        RAISE EXCEPTION 'PG baseline used Custom Scan at %', stage;
    END IF;
    EXECUTE 'CREATE TEMP TABLE res_pg AS ' || q;
    SELECT count(*) INTO diff_ab FROM (SELECT * FROM res_sift EXCEPT ALL SELECT * FROM res_pg) d;
    SELECT count(*) INTO diff_ba FROM (SELECT * FROM res_pg EXCEPT ALL SELECT * FROM res_sift) d;
    SELECT count(*) INTO nrows FROM res_sift;
    IF diff_ab <> 0 OR diff_ba <> 0 OR nrows = 0 THEN
        RAISE EXCEPTION 'Parity mismatch at %: diff_ab=%, diff_ba=%, rows=%', stage, diff_ab, diff_ba, nrows;
    END IF;
END$$;

-- 1. Single-pass query: exactly 1 lookup relation walk across 4 list_lookup indexes.
DO $$
DECLARE
    j jsonb;
    st record;
BEGIN
    PERFORM * FROM pg_temp.lookup_plan_stats(true);
    EXECUTE $q$
        EXPLAIN (FORMAT JSON)
        SELECT CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.label END AS label,
               avg(i.val) AS avg_v,
               count(f.id) AS n
        FROM facts f
        JOIN dim_entity e ON e.id = f.entity_id
        CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS i(tag text, code text, flag text, val float8)
        LEFT JOIN LATERAL (
            SELECT m.label, m.band
            FROM dim_rules m
            WHERE m.label IS NOT NULL
              AND m.kind = e.kind
              AND m.tag = i.tag
              AND m.code = i.code
              AND NOT jsonb_exists(f.doc, 'fixed')
            LIMIT 1
        ) r ON true
        WHERE f.inactive IS NULL
          AND f.event_date BETWEEN date '2025-05-01' AND date '2025-07-31'
          AND i.val IS NOT NULL
        GROUP BY 1
    $q$ INTO j;
    SELECT * INTO st FROM pg_temp.lookup_plan_stats(false);
    IF st.lookup_rel_walks > 3 OR st.lookup_rel_nodes > 50 OR st.lookup_rel_hits < 5 THEN
        RAISE EXCEPTION 'Expected single-query walks <= 3, nodes <= 50, hits >= 5, got walks=% nodes=% hits=% cand_loads=% cand_hits=%',
            st.lookup_rel_walks, st.lookup_rel_nodes, st.lookup_rel_hits, st.cand_loads, st.cand_hits;
    END IF;
    IF st.cand_loads > 4 OR st.cand_hits < 4 THEN
        RAISE EXCEPTION 'Expected single-query cand_loads <= 4 and cand_hits >= 4, got cand_loads=% cand_hits=%',
            st.cand_loads, st.cand_hits;
    END IF;
END$$;
SELECT 'single_pass_walk_ok' AS check_0;

-- 2. Multi-arm two-level parity + bounded walk/node/load counts on 4 list_lookup preagg indexes.
CALL pg_temp.check_parity('initial');

DO $$
DECLARE
    q text := pg_temp.target_sql();
    j jsonb;
    st record;
BEGIN
    PERFORM * FROM pg_temp.lookup_plan_stats(true);
    EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
    SELECT * INTO st FROM pg_temp.lookup_plan_stats(false);
    IF NOT jsonb_path_exists(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")') THEN
        RAISE EXCEPTION 'Expected Sift Two-Level Aggregate in plan';
    END IF;
    IF st.lookup_rel_walks > 8 OR st.lookup_rel_nodes > 300 THEN
        RAISE EXCEPTION 'Expected bounded walks <= 8 and nodes <= 300, got walks=% nodes=% hits=% cand_loads=% cand_hits=%',
            st.lookup_rel_walks, st.lookup_rel_nodes, st.lookup_rel_hits, st.cand_loads, st.cand_hits;
    END IF;
    IF st.lookup_rel_hits < 10 THEN
        RAISE EXCEPTION 'Expected lookup_rel_hits >= 10, got walks=% hits=%',
            st.lookup_rel_walks, st.lookup_rel_hits;
    END IF;
    IF st.cand_loads > 4 OR st.cand_hits < 8 THEN
        RAISE EXCEPTION 'Expected cand_loads <= 4 and cand_hits >= 8, got cand_loads=% cand_hits=%',
            st.cand_loads, st.cand_hits;
    END IF;
END$$;
SELECT 'walk_cache_ok' AS check_1;

-- 2. Lookup relation replaced between statements (rename + recreate with new OID & values).
ALTER TABLE dim_rules RENAME TO dim_rules_saved;
CREATE TABLE dim_rules (
    id int PRIMARY KEY,
    kind text NOT NULL,
    tag text NOT NULL,
    code text NOT NULL,
    label text,
    band text
);
INSERT INTO dim_rules
SELECT i, 'k' || (i % 4), 't' || ((i / 4) % 8), 'c' || ((i / 32) % 8),
       'replaced_' || ((i / 4) % 4), 'rbnd_' || ((i / 32) % 4)
FROM generate_series(0, 255) i;
CREATE UNIQUE INDEX dim_rules_new_key ON dim_rules (kind, tag, code);
ANALYZE dim_rules;

CALL pg_temp.check_parity('replaced_lookup_table');
SELECT 'replaced_table_parity_ok' AS check_2;

-- Restore original dim_rules and verify parity again.
DROP TABLE dim_rules;
ALTER TABLE dim_rules_saved RENAME TO dim_rules;
CALL pg_temp.check_parity('restored_lookup_table');
SELECT 'restored_table_parity_ok' AS check_3;

-- 3. Lookup relation shadowed via search_path between statements.
CREATE TABLE plan_lookup_rel_cache_alt.dim_rules (
    id int PRIMARY KEY,
    kind text NOT NULL,
    tag text NOT NULL,
    code text NOT NULL,
    label text,
    band text
);
INSERT INTO plan_lookup_rel_cache_alt.dim_rules
SELECT i, 'k' || (i % 4), 't' || ((i / 4) % 8), 'c' || ((i / 32) % 8),
       'shadow_' || ((i / 4) % 4), 'sbnd_' || ((i / 32) % 4)
FROM generate_series(0, 255) i;
CREATE UNIQUE INDEX dim_rules_alt_key ON plan_lookup_rel_cache_alt.dim_rules (kind, tag, code);
ANALYZE plan_lookup_rel_cache_alt.dim_rules;

SET search_path = plan_lookup_rel_cache_alt, plan_lookup_rel_cache, public;
CALL pg_temp.check_parity('shadowed_search_path');
SELECT 'shadowed_search_path_ok' AS check_4;

SET search_path = plan_lookup_rel_cache, public;
DROP SCHEMA plan_lookup_rel_cache_alt CASCADE;
DROP SCHEMA plan_lookup_rel_cache CASCADE;
