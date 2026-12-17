-- Lazy SEC_LOOKUP_DEPS loading in sift_derived_list_open_query():
-- 1. Current lookup stamps: query opens only SEC_DERIVED_LIST and does not read
--    SEC_LOOKUP_DEPS (blocks fetched <= 45% of index size) with exact PG parity.
-- 2. Stale lookup stamps (unrelated rule update, referenced rule update, entity
--    update): deps load on demand via sift_derived_list_load_deps(), staleness
--    detection works, and query results keep exact PG parity.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '16MB';
SET maintenance_work_mem = '96MB';

CREATE TEMP TABLE dim_entity (
    id int PRIMARY KEY,
    kind text NOT NULL
);
INSERT INTO dim_entity
SELECT i, 'k' || (i % 4)
FROM generate_series(1, 64) i;
CREATE INDEX dim_entity_col ON dim_entity USING sift_col (id, kind) WITH (track_changes = id);

CREATE TEMP TABLE dim_group_members (
    gid int NOT NULL,
    entity_id int NOT NULL,
    PRIMARY KEY (gid, entity_id)
);
INSERT INTO dim_group_members
SELECT 1 + (i % 4), i
FROM generate_series(1, 64) i;

CREATE TEMP TABLE dim_rules (
    id int PRIMARY KEY,
    flags int[],
    kind text NOT NULL,
    tag text NOT NULL,
    code text NOT NULL,
    label text,
    band text
);
INSERT INTO dim_rules
SELECT
    i,
    NULL::int[],
    'k' || (i % 4),
    md5('t' || i::text),
    md5('c' || i::text),
    'lbl' || ((i / 4) % 4),
    'bnd' || ((i / 16) % 8)
FROM generate_series(1, 4096) i;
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
    1 + (i % 64),
    date '2025-07-01' + ((i * 3) % 62),
    NULL,
    jsonb_build_object(
        'items',
        jsonb_build_array(
            jsonb_build_object(
                'tag', md5('t' || (1 + (i % 4096))::text),
                'code', md5('c' || (1 + (i % 4096))::text),
                'flag', CASE WHEN i % 3 = 0 THEN 'x' ELSE 'y' END,
                'val', (5 + (i % 6))::float8
            ),
            jsonb_build_object(
                'tag', md5('t' || (1 + ((i + 13) % 4096))::text),
                'code', md5('c' || (1 + ((i + 13) % 4096))::text),
                'flag', 'x',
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

VACUUM (FREEZE, ANALYZE) dim_entity, dim_group_members, dim_rules, facts;

CREATE FUNCTION pg_temp.target_sql() RETURNS text LANGUAGE sql IMMUTABLE AS $fn$
SELECT $q$
WITH chosen AS MATERIALIZED (
    SELECT id, kind FROM dim_entity
    WHERE id IN (SELECT entity_id FROM dim_group_members WHERE gid = 1)
),
slots(slot) AS (VALUES ('p'::text), ('q'::text)),
active AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, e.kind, f.doc, 'p'::text AS slot
    FROM facts f JOIN chosen e ON e.id = f.entity_id
    WHERE f.inactive IS NULL AND f.event_date BETWEEN date '2025-08-01' AND date '2025-08-31'
    UNION ALL
    SELECT f.id, f.entity_id, e.kind, f.doc, 'q'::text AS slot
    FROM facts f JOIN chosen e ON e.id = f.entity_id
    WHERE f.inactive IS NULL AND f.event_date BETWEEN date '2025-07-01' AND date '2025-07-31'
),
expanded AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, f.slot,
           CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.label END AS label,
           i.flag, i.val
    FROM active f
    CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS i(tag text, code text, flag text, val float8)
    LEFT JOIN LATERAL (
        SELECT m.label
        FROM dim_rules m
        WHERE COALESCE(m.flags, '{}'::int[]) = '{}'::int[]
          AND m.label IS NOT NULL
          AND m.kind = f.kind
          AND m.tag = i.tag
          AND m.code = i.code
          AND NOT jsonb_exists(f.doc, 'fixed')
        LIMIT 1
    ) r ON true
    WHERE i.val IS NOT NULL
),
cells AS (
    SELECT id, entity_id, slot, label, avg(val) AS v,
           count(id) FILTER (WHERE flag = 'x') AS x, count(id) AS n
    FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4
    UNION ALL
    SELECT id, entity_id, slot, NULL::text, avg(val),
           count(id) FILTER (WHERE flag = 'x'), count(id)
    FROM expanded GROUP BY 1, 2, 3
)
SELECT slot, label, round(avg(v)::numeric, 6) AS avg_v,
       sum(x) AS sx, sum(n) AS sn, count(DISTINCT id) AS nf
FROM slots LEFT JOIN cells USING (slot)
GROUP BY 1, 2
ORDER BY 1, 2 NULLS LAST
$q$;
$fn$;

CREATE TEMP TABLE checks (
    stage text PRIMARY KEY,
    nrows int,
    diff int,
    stored_arms int,
    stored_grans int,
    pa_blks bigint,
    fetched bigint
);

CREATE PROCEDURE pg_temp.check_stage(p_stage text) LANGUAGE plpgsql AS $$
DECLARE
    pa_oid regclass := 'facts_items_lbl_preagg'::regclass;
    pa_blks bigint := pg_relation_size(pa_oid) / 8192;
    b0 bigint;
    b1 bigint;
    j jsonb;
    p jsonb;
    g jsonb;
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
    -- Warm once, then measure blocks fetched from the preagg index.
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || pg_temp.target_sql() INTO j;
    b0 := pg_stat_get_xact_blocks_fetched(pa_oid);
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE sift_out AS ' || pg_temp.target_sql() INTO j;
    b1 := pg_stat_get_xact_blocks_fetched(pa_oid);

    SELECT count(*) INTO nr FROM sift_out;
    SELECT count(*) INTO d FROM (
        (TABLE ref_out EXCEPT ALL TABLE sift_out)
        UNION ALL
        (TABLE sift_out EXCEPT ALL TABLE ref_out)
    ) x;

    p := j #> '{0,Plan}';
    g := p #> '{Sift,Granules}';
    INSERT INTO checks VALUES (
        p_stage,
        nr,
        d,
        COALESCE((p->>'Stored Preaggregate Arms')::int, 0),
        COALESCE((g->>'Answered From Stored Aggregates')::int, 0),
        pa_blks,
        b1 - b0
    );
    DROP TABLE ref_out, sift_out;
END $$;

-- 1. Current stamps: stored preagg used, SEC_LOOKUP_DEPS not read.
CALL pg_temp.check_stage('current_stamps');

-- 2. Stale stamps via unrelated rule update: deps loaded on demand, stored preagg still valid.
UPDATE dim_rules SET label = 'lbl_unrelated' WHERE id = 4096;
CALL pg_temp.check_stage('stale_unrelated_rule');

-- 3. Stale stamps via referenced rule update: deps loaded, stale granule detected, parity preserved.
UPDATE dim_rules
SET label = 'lbl_updated'
WHERE id = 4;
CALL pg_temp.check_stage('stale_referenced_rule');

-- 4. Stale stamps via queried entity update: parity preserved.
UPDATE dim_entity SET kind = 'k2' WHERE id = 4;
CALL pg_temp.check_stage('stale_entity');

SELECT stage,
       nrows > 0 AS non_empty,
       diff = 0 AS parity_ok,
       stored_arms >= 2 AS stored_arms_ok,
       stored_grans > 0 AS stored_grans_ok,
       fetched <= (pa_blks * 45) / 100 AS lazy_deps_ok
FROM checks
WHERE stage = 'current_stamps';

SELECT c.stage,
       c.nrows > 0 AS non_empty,
       c.diff = 0 AS parity_ok,
       c.fetched > cur.fetched AS deps_loaded_on_stale
FROM checks c
CROSS JOIN (SELECT fetched FROM checks WHERE stage = 'current_stamps') cur
WHERE c.stage IN ('stale_unrelated_rule', 'stale_referenced_rule', 'stale_entity')
ORDER BY c.stage;

DROP PROCEDURE pg_temp.check_stage(text);
DROP FUNCTION pg_temp.target_sql();
DROP TABLE checks, facts, dim_rules, dim_group_members, dim_entity;
