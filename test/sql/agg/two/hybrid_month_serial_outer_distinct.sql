-- Hybrid month coverage plus boundary streaming must not activate StreamOuterPlan
-- / sift_two_fold_partials() on a TwoFold already seeded by stored monthly cubes:
-- resetting dist_count_pieces splits COUNT(DISTINCT entity_id) across gflat and
-- tiered distinct stores, doubling the distinct count instead of deduplicating.
-- Each month holds enough rows per entity that the stored month read costs less than
-- streaming, so the planner reads the stored cubes without agg_force.
-- Facts keep one tag for 24 rows so the per-fact rollups fold about three facts
-- an entity-month and stay stored; with a new tag every 6 rows they fold under
-- two, are left out, and every arm answers from rows with the same result.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET maintenance_work_mem = '96MB';

CREATE SCHEMA two_hybrid_serial_distinct;
SET search_path = two_hybrid_serial_distinct, public;

CREATE TABLE dim_entity (
    id int PRIMARY KEY,
    kind text NOT NULL
);
INSERT INTO dim_entity
SELECT i, 'k' || (i % 4)
FROM generate_series(0, 111) i;

CREATE TABLE dim_group_members (
    gid int NOT NULL,
    entity_id int NOT NULL,
    PRIMARY KEY (gid, entity_id)
);
INSERT INTO dim_group_members
SELECT i % 16, i
FROM generate_series(0, 111) i;

CREATE TABLE dim_rules (
    id int PRIMARY KEY,
    kind text NOT NULL,
    tag text NOT NULL,
    code text NOT NULL,
    label text,
    band text,
    ids int[]
);
INSERT INTO dim_rules
SELECT i,
       'k' || (i % 4),
       't' || ((i / 4) % 8),
       'c' || ((i / 32) % 8),
       'a' || ((i / 4) % 4),
       'b' || ((i / 32) % 4),
       NULL
FROM generate_series(0, 255) i;
CREATE UNIQUE INDEX rule_key ON dim_rules (kind, tag, code);

CREATE TABLE facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    event_date date NOT NULL,
    doc jsonb NOT NULL,
    inactive timestamp
);
CREATE FUNCTION pg_temp.fact_rows(tag_run int) RETURNS SETOF facts LANGUAGE sql AS $f$
SELECT i,
       i / 592,
       (date '2024-07-01' + (i % 6) * interval '1 month')::date
         + ((i / 6) % CASE WHEN i % 6 IN (2, 4) THEN 30 ELSE 31 END),
       jsonb_build_object(
           'items',
           jsonb_build_array(
               jsonb_build_object('tag', 't' || (k % 4), 'code', 'c' || k, 'flag', 'x', 'val', (i / 6 % 9)::float8),
               jsonb_build_object('tag', 't' || (k % 4), 'code', 'c' || ((k + 1) % 8), 'flag', 'y', 'val', ((i / 6 % 9) + 1)::float8),
               jsonb_build_object('tag', 't' || (k % 4), 'code', 'c' || ((k + 2) % 8), 'flag', 'z', 'val', ((i / 6 % 9) + 2)::float8)
           )
       ) || CASE WHEN i % 1024 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb,
       NULL::timestamp
FROM generate_series(0, 66303) i  -- 592 rows per entity: a stored month read costs less than streaming them
CROSS JOIN LATERAL (SELECT (i / tag_run) % 4 AS k) codes
$f$;
INSERT INTO facts SELECT * FROM pg_temp.fact_rows(24);

VACUUM (FREEZE, ANALYZE) dim_entity, dim_group_members, dim_rules, facts;

CREATE INDEX entity_log ON dim_entity USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX rules_log ON dim_rules USING sift_col (id) WITH (track_changes = 'id');
CREATE PROCEDURE pg_temp.index_facts() LANGUAGE plpgsql AS $p$
BEGIN
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, doc, inactive)
    WITH (
        key_order = 'entity_id, event_date',
        time_slice = '1 year',
        preagg = 'off',
        paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}'
    );
CREATE INDEX monthly ON facts USING sift_preagg (entity_id, date_trunc('month', event_date::timestamp))
    WITH (
        base = 'facts_col',
        unnest = 'doc.items',
        dims = 'label,band',
        granularity = part,
        element_enum = flag,
        measures = 'avg(val),count(val),buckets(val,6,8),per_fact',
        list_lookup = 'entity_id -> dim_entity(id,kind) | dim_rules(kind,tag=tag,code=code) -> (label,band) '
                      'where COALESCE(ids, ''{}''::integer[]) = ''{}''::integer[] AND label IS NOT NULL bypass doc.fixed'
    )
    WHERE inactive IS NULL;
END $p$;
CALL pg_temp.index_facts();

CREATE FUNCTION pg_temp.check_hybrid(par_workers int)
RETURNS TABLE (
    par int,
    streamed_arms int,
    stored_arms int,
    min_ne bigint,
    max_ne bigint,
    diff_rows bigint
) LANGUAGE plpgsql AS $$
DECLARE
    q text := $q$
        WITH chosen AS MATERIALIZED (
            SELECT * FROM dim_entity WHERE id IN (SELECT entity_id FROM dim_group_members WHERE gid = 1)
        ),
        slots(slot) AS (VALUES ('p'), ('q')),
        active AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, e.kind, f.doc, 'p'::text AS slot
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE inactive IS NULL AND event_date BETWEEN date '2024-07-15' AND date '2024-09-14'
            UNION ALL
            SELECT f.id, f.entity_id, e.kind, f.doc, 'q'::text AS slot
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE inactive IS NULL AND event_date BETWEEN date '2024-10-15' AND date '2024-12-15'
        ),
        expanded AS NOT MATERIALIZED (
            SELECT f.id, entity_id, slot,
                   CASE WHEN jsonb_exists(doc, 'fixed') THEN i.tag ELSE r.label END AS label,
                   CASE WHEN jsonb_exists(doc, 'fixed') THEN i.code ELSE r.band END AS band,
                   i.flag, i.val
            FROM active f
            CROSS JOIN LATERAL jsonb_to_recordset(doc['items']) i(tag text, code text, flag text, val float8)
            LEFT JOIN LATERAL (
                SELECT label, band FROM dim_rules m
                WHERE coalesce(ids, '{}'::int[]) = '{}'::int[] AND label IS NOT NULL
                  AND m.kind = f.kind AND m.tag = i.tag AND m.code = i.code
                  AND NOT jsonb_exists(doc, 'fixed')
                LIMIT 1
            ) r ON true
            WHERE i.val IS NOT NULL
        ),
        cells AS (
            SELECT id, entity_id, slot, label, band, avg(val) AS v,
                   count(id) FILTER (WHERE flag = 'x') AS x,
                   count(id) FILTER (WHERE flag = 'y') AS y,
                   count(id) FILTER (WHERE flag = 'z') AS z,
                   count(id) AS n
            FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4, 5
            UNION ALL
            SELECT id, entity_id, slot, label, NULL::text, avg(val),
                   count(id) FILTER (WHERE flag = 'x'),
                   count(id) FILTER (WHERE flag = 'y'),
                   count(id) FILTER (WHERE flag = 'z'),
                   count(id)
            FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4
            UNION ALL
            SELECT id, entity_id, slot, NULL::text, NULL::text, avg(val),
                   count(id) FILTER (WHERE flag = 'x'),
                   count(id) FILTER (WHERE flag = 'y'),
                   count(id) FILTER (WHERE flag = 'z'),
                   count(id)
            FROM expanded GROUP BY 1, 2, 3
        )
        SELECT slot, label, band, avg(v) AS v, sum(x) AS sx, sum(y) AS sy, sum(z) AS sz, sum(n) AS sn,
               count(DISTINCT id) AS nf,
               count(DISTINCT entity_id) AS ne,
               count(DISTINCT id) FILTER (WHERE v >= 8) AS hi,
               count(DISTINCT id) FILTER (WHERE v < 6) AS lo
        FROM slots LEFT JOIN cells USING (slot)
        GROUP BY 1, 2, 3
    $q$;
    j jsonb;
    p jsonb;
BEGIN
    PERFORM set_config('max_parallel_workers_per_gather', par_workers::text, true);
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) ' || q INTO j;
    p := j #> '{0,Plan}';
    IF p->>'Custom Plan Provider' IS DISTINCT FROM 'Sift Two-Level Aggregate' THEN
        RAISE EXCEPTION 'Expected Sift Two-Level Aggregate, got %', p->>'Custom Plan Provider';
    END IF;
    EXECUTE 'CREATE TEMP TABLE got AS ' || q;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;

    par := par_workers;
    streamed_arms := coalesce((p->>'Streamed Arms')::int, 0);
    stored_arms := coalesce((p->>'Stored Preaggregate Arms')::int, 0);
    SELECT min(ne), max(ne) INTO min_ne, max_ne FROM got WHERE nf > 0;
    SELECT count(*) INTO diff_rows
    FROM ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) d;

    DROP TABLE got, wanted;
    RETURN NEXT;
END$$;

SELECT * FROM pg_temp.check_hybrid(0);
SELECT * FROM pg_temp.check_hybrid(2);

DROP INDEX monthly, facts_col;
TRUNCATE facts;
INSERT INTO facts SELECT * FROM pg_temp.fact_rows(6);
VACUUM (FREEZE, ANALYZE) facts;
CALL pg_temp.index_facts();
SELECT * FROM pg_temp.check_hybrid(0);
SELECT * FROM pg_temp.check_hybrid(2);

DROP FUNCTION pg_temp.check_hybrid(int);
DROP SCHEMA two_hybrid_serial_distinct CASCADE;

-- Small serial outer distinct case where streaming wins over stored month reads,
-- exercising StreamOuterPlan (sift_two_stream_outer_begin_fact / sift_two_stream_outer_add).
CREATE SCHEMA two_hybrid_stream_distinct;
SET search_path = two_hybrid_stream_distinct, public;

CREATE TABLE dim_entity (
    id int PRIMARY KEY,
    kind text NOT NULL
);
INSERT INTO dim_entity
SELECT i, 'k' || (i % 4)
FROM generate_series(0, 111) i;

CREATE TABLE dim_group_members (
    gid int NOT NULL,
    entity_id int NOT NULL,
    PRIMARY KEY (gid, entity_id)
);
INSERT INTO dim_group_members
SELECT i % 16, i
FROM generate_series(0, 111) i;

CREATE TABLE dim_rules (
    id int PRIMARY KEY,
    kind text NOT NULL,
    tag text NOT NULL,
    code text NOT NULL,
    label text,
    band text,
    ids int[]
);
INSERT INTO dim_rules
SELECT i,
       'k' || (i % 4),
       't' || ((i / 4) % 8),
       'c' || ((i / 32) % 8),
       'a' || ((i / 4) % 4),
       'b' || ((i / 32) % 4),
       NULL
FROM generate_series(0, 255) i;
CREATE UNIQUE INDEX rule_key ON dim_rules (kind, tag, code);

CREATE TABLE facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    event_date date NOT NULL,
    doc jsonb NOT NULL,
    inactive timestamp
);
INSERT INTO facts
SELECT i,
       i / 37,
       (date '2024-07-01' + (i % 6) * interval '1 month')::date
         + ((i / 6) % CASE WHEN i % 6 IN (2, 4) THEN 30 ELSE 31 END),
       jsonb_build_object(
           'items',
           jsonb_build_array(
               jsonb_build_object('tag', 't' || (k % 4), 'code', 'c' || k, 'flag', 'x', 'val', (i / 6 % 9)::float8),
               jsonb_build_object('tag', 't' || (k % 4), 'code', 'c' || ((k + 1) % 8), 'flag', 'y', 'val', ((i / 6 % 9) + 1)::float8),
               jsonb_build_object('tag', 't' || (k % 4), 'code', 'c' || ((k + 2) % 8), 'flag', 'z', 'val', ((i / 6 % 9) + 2)::float8)
           )
       ) || CASE WHEN i % 1024 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb,
       NULL
FROM generate_series(0, 4143) i
CROSS JOIN LATERAL (SELECT (i / 6) % 4 AS k) codes;

VACUUM (FREEZE, ANALYZE) dim_entity, dim_group_members, dim_rules, facts;

CREATE INDEX entity_log ON dim_entity USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX rules_log ON dim_rules USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, doc, inactive)
    WITH (
        key_order = 'entity_id, event_date',
        time_slice = '1 year',
        preagg = 'off',
        paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}'
    );
CREATE INDEX monthly ON facts USING sift_preagg (entity_id, date_trunc('month', event_date::timestamp))
    WITH (
        base = 'facts_col',
        unnest = 'doc.items',
        dims = 'label,band',
        granularity = part,
        element_enum = flag,
        measures = 'avg(val),count(val),buckets(val,6,8),per_fact',
        list_lookup = 'entity_id -> dim_entity(id,kind) | dim_rules(kind,tag=tag,code=code) -> (label,band) '
                      'where COALESCE(ids, ''{}''::integer[]) = ''{}''::integer[] AND label IS NOT NULL bypass doc.fixed'
    )
    WHERE inactive IS NULL;

CREATE FUNCTION pg_temp.check_stream(par_workers int)
RETURNS TABLE (
    par int,
    streamed_arms int,
    stored_arms int,
    min_ne bigint,
    max_ne bigint,
    diff_rows bigint
) LANGUAGE plpgsql AS $$
DECLARE
    q text := $q$
        WITH chosen AS MATERIALIZED (
            SELECT * FROM dim_entity WHERE id IN (SELECT entity_id FROM dim_group_members WHERE gid = 1)
        ),
        slots(slot) AS (VALUES ('p'), ('q')),
        active AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, e.kind, f.doc, 'p'::text AS slot
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE inactive IS NULL AND event_date BETWEEN date '2024-07-15' AND date '2024-09-14'
            UNION ALL
            SELECT f.id, f.entity_id, e.kind, f.doc, 'q'::text AS slot
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE inactive IS NULL AND event_date BETWEEN date '2024-10-15' AND date '2024-12-15'
        ),
        expanded AS NOT MATERIALIZED (
            SELECT f.id, entity_id, slot,
                   CASE WHEN jsonb_exists(doc, 'fixed') THEN i.tag ELSE r.label END AS label,
                   CASE WHEN jsonb_exists(doc, 'fixed') THEN i.code ELSE r.band END AS band,
                   i.flag, i.val
            FROM active f
            CROSS JOIN LATERAL jsonb_to_recordset(doc['items']) i(tag text, code text, flag text, val float8)
            LEFT JOIN LATERAL (
                SELECT label, band FROM dim_rules m
                WHERE coalesce(ids, '{}'::int[]) = '{}'::int[] AND label IS NOT NULL
                  AND m.kind = f.kind AND m.tag = i.tag AND m.code = i.code
                  AND NOT jsonb_exists(doc, 'fixed')
                LIMIT 1
            ) r ON true
            WHERE i.val IS NOT NULL
        ),
        cells AS (
            SELECT id, entity_id, slot, label, band, avg(val) AS v,
                   count(id) FILTER (WHERE flag = 'x') AS x,
                   count(id) FILTER (WHERE flag = 'y') AS y,
                   count(id) FILTER (WHERE flag = 'z') AS z,
                   count(id) AS n
            FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4, 5
            UNION ALL
            SELECT id, entity_id, slot, label, NULL::text, avg(val),
                   count(id) FILTER (WHERE flag = 'x'),
                   count(id) FILTER (WHERE flag = 'y'),
                   count(id) FILTER (WHERE flag = 'z'),
                   count(id)
            FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4
            UNION ALL
            SELECT id, entity_id, slot, NULL::text, NULL::text, avg(val),
                   count(id) FILTER (WHERE flag = 'x'),
                   count(id) FILTER (WHERE flag = 'y'),
                   count(id) FILTER (WHERE flag = 'z'),
                   count(id)
            FROM expanded GROUP BY 1, 2, 3
        )
        SELECT slot, label, band, avg(v) AS v, sum(x) AS sx, sum(y) AS sy, sum(z) AS sz, sum(n) AS sn,
               count(DISTINCT id) AS nf,
               count(DISTINCT entity_id) AS ne,
               count(DISTINCT id) FILTER (WHERE v >= 8) AS hi,
               count(DISTINCT id) FILTER (WHERE v < 6) AS lo
        FROM slots LEFT JOIN cells USING (slot)
        GROUP BY 1, 2, 3
    $q$;
    j jsonb;
    p jsonb;
BEGIN
    PERFORM set_config('max_parallel_workers_per_gather', par_workers::text, true);
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) ' || q INTO j;
    p := j #> '{0,Plan}';
    IF p->>'Custom Plan Provider' IS DISTINCT FROM 'Sift Two-Level Aggregate' THEN
        RAISE EXCEPTION 'Expected Sift Two-Level Aggregate, got %', p->>'Custom Plan Provider';
    END IF;
    EXECUTE 'CREATE TEMP TABLE got AS ' || q;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;

    par := par_workers;
    streamed_arms := coalesce((p->>'Streamed Arms')::int, 0);
    stored_arms := coalesce((p->>'Stored Preaggregate Arms')::int, 0);
    SELECT min(ne), max(ne) INTO min_ne, max_ne FROM got WHERE nf > 0;
    SELECT count(*) INTO diff_rows
    FROM ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) d;

    DROP TABLE got, wanted;
    RETURN NEXT;
END$$;

SELECT * FROM pg_temp.check_stream(0);
SELECT * FROM pg_temp.check_stream(2);

DROP FUNCTION pg_temp.check_stream(int);
DROP SCHEMA two_hybrid_stream_distinct CASCADE;
RESET search_path;
