-- Hybrid interior-month folding and multi-arm boundary streaming under a star-bound
-- sift_scope route on adjacent 62-day non-calendar windows:
-- Incremental monthly inserts + maintenance + deletes keep stored interior months and
-- single-pass routed boundary streaming active across total, lookup-dim, and fact-dim views.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET maintenance_work_mem = '96MB';

CREATE SCHEMA two_hybrid_scope;
SET search_path = two_hybrid_scope, public;

CREATE TABLE dim_entity(id int PRIMARY KEY, kind text NOT NULL, region varchar NOT NULL);
INSERT INTO dim_entity
SELECT i,
       'k' || (CASE WHEN i % 10 < 7 THEN 0 WHEN i % 10 < 9 THEN 1 ELSE 2 END),
       'r' || (CASE WHEN i % 20 < 12 THEN 0 WHEN i % 20 < 17 THEN 1 ELSE (i % 5) END)
FROM generate_series(0, 239) i;

CREATE TABLE dim_group_members(gid int, entity_id int, PRIMARY KEY(gid, entity_id));
INSERT INTO dim_group_members SELECT i % 20, i FROM generate_series(0, 239) i;

CREATE TABLE dim_rules(id int PRIMARY KEY, kind text, tag text, code text, label text, band text, ids int[]);
INSERT INTO dim_rules
SELECT i, 'k' || (i % 4), 't' || (i / 4 % 16), 'c' || (i / 64),
       'a' || (i / 4 % 5), 'b' || (i / 64 % 6), NULL
FROM generate_series(0, 1023) i;
CREATE UNIQUE INDEX rule_key ON dim_rules(kind, tag, code);

CREATE TABLE facts(
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    event_date date NOT NULL,
    segment varchar,
    doc jsonb,
    inactive timestamp
);

CREATE INDEX entity_log ON dim_entity USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX rules_log ON dim_rules USING sift_col(id) WITH (track_changes = 'id');

CREATE INDEX facts_col ON facts USING sift_col(id, entity_id, event_date, segment, doc, inactive)
WITH (key_order = 'entity_id,event_date', time_slice = '1 year', preagg = 'off',
      paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}');

CREATE INDEX facts_scope ON facts USING sift_scope(entity_id, event_date)
WITH (pairs = 'dim_group_members(entity_id, gid) using dim_group_members_pkey');

CREATE INDEX monthly ON facts USING sift_preagg(entity_id, date_trunc('month', event_date::timestamp))
WITH (base = 'facts_col', unnest = 'doc.items', dims = 'label,band', granularity = part, element_enum = flag,
      measures = 'avg(val),count(val),buckets(val,6,8),per_fact',
      list_lookup = 'entity_id -> dim_entity(id,kind) | dim_rules(kind,tag=tag,code=code) -> (label,band) '
                    'where COALESCE(ids, ''{}''::integer[]) = ''{}''::integer[] AND label IS NOT NULL bypass doc.fixed')
WHERE inactive IS NULL;

CREATE INDEX coarse ON facts USING sift_preagg(entity_id, date_trunc('month', event_date::timestamp))
WITH (base = 'facts_col', unnest = 'doc.items', dims = 'label', granularity = part, element_enum = flag,
      measures = 'avg(val),count(val),buckets(val,6,8),per_fact',
      list_lookup = 'entity_id -> dim_entity(id,kind) | dim_rules(kind,tag=tag,code=code) -> (label,band) '
                    'where COALESCE(ids, ''{}''::integer[]) = ''{}''::integer[] AND label IS NOT NULL bypass doc.fixed')
WHERE inactive IS NULL;

-- Incremental monthly batches with skewed entity cardinality and uneven monthly density
DO $$
DECLARE b int; n int; base_id int := 0; d_start date; d_span int;
BEGIN
    FOR b IN 0..5 LOOP
        d_start := (date '2025-05-01' + b * interval '1 month')::date;
        d_span := CASE WHEN b IN (1, 3, 5) THEN 30 ELSE 31 END;
        n := CASE b WHEN 0 THEN 900 WHEN 1 THEN 1400 WHEN 2 THEN 1800 WHEN 3 THEN 2000 WHEN 4 THEN 1300 ELSE 700 END;
        INSERT INTO facts
        SELECT base_id + i,
               CASE WHEN i % 5 < 3 THEN (i % 60) ELSE (60 + (i % 180)) END,
               d_start + (i % d_span),
               CASE WHEN i % 10 < 5 THEN 's0' WHEN i % 10 < 8 THEN 's1' WHEN i % 10 < 9 THEN 's2' ELSE NULL END,
               jsonb_build_object('items', jsonb_build_array(
                   jsonb_build_object('tag', 't' || (k % 4), 'code', 'c' || k, 'flag', 'x', 'val', (i % 9) + 1),
                   jsonb_build_object('tag', 't' || (k % 4), 'code', 'c' || (k + 1), 'flag', 'y', 'val', (i % 9) + 1.5),
                   jsonb_build_object('tag', 't' || (k % 4), 'code', 'c' || (k + 2), 'flag', 'z', 'val', (i % 9) + 2)))
               || CASE WHEN (base_id + i) % 2048 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb,
               NULL
        FROM generate_series(0, n - 1) i
        CROSS JOIN LATERAL (SELECT (i / 3) % (CASE WHEN i % 4 = 1 THEN 2 ELSE 8 END) AS k) codes;
        base_id := base_id + n;
        PERFORM sift.maintain('facts_col');
        PERFORM sift.maintain('facts_scope');
        PERFORM sift.maintain('monthly');
        PERFORM sift.maintain('coarse');
    END LOOP;
END $$;
VACUUM ANALYZE dim_entity, dim_group_members, dim_rules, facts;

CREATE TEMP TABLE results(
    stage text PRIMARY KEY,
    diff int NOT NULL,
    routed bool NOT NULL,
    streamed int NOT NULL,
    stored_arms int NOT NULL,
    raw int NOT NULL,
    stored int NOT NULL,
    priced_pages bigint,
    summary_blocks bigint NOT NULL
);

CREATE PROCEDURE pg_temp.probe(stage text, dim_expr text, runs int DEFAULT 1, force bool DEFAULT false) LANGUAGE plpgsql AS $$
DECLARE
    q text := format($q$
        WITH chosen AS MATERIALIZED (
            SELECT * FROM dim_entity WHERE id IN (SELECT entity_id FROM dim_group_members WHERE gid = 1)
        ), slots(slot) AS (VALUES ('p'), ('q')), active AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, e.kind, f.doc, 'p'::text AS slot, %1$s AS dim
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE inactive IS NULL AND event_date >= '2025-07-15' AND event_date <= '2025-09-14'
            UNION ALL
            SELECT f.id, f.entity_id, e.kind, f.doc, 'q'::text AS slot, %1$s AS dim
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE inactive IS NULL AND event_date >= '2025-05-14' AND event_date <= '2025-07-14'
        ), expanded AS NOT MATERIALIZED (
            SELECT f.id, entity_id, slot, dim,
                   CASE WHEN jsonb_exists(doc, 'fixed') THEN i.tag ELSE r.label END AS label,
                   CASE WHEN jsonb_exists(doc, 'fixed') THEN i.code ELSE r.band END AS band,
                   i.flag, i.val
            FROM active f CROSS JOIN LATERAL jsonb_to_recordset(doc['items']) i(tag text, code text, flag text, val float8)
            LEFT JOIN LATERAL (
                SELECT label, band FROM dim_rules m
                WHERE coalesce(ids, '{}'::int[]) = '{}'::int[] AND label IS NOT NULL
                  AND m.kind = f.kind AND m.tag = i.tag AND m.code = i.code
                  AND NOT jsonb_exists(doc, 'fixed')
                LIMIT 1
            ) r ON true
            WHERE i.val IS NOT NULL
        ), cells AS (
            SELECT id, entity_id, slot, dim, label, band, avg(val) AS v,
                   count(id) FILTER (WHERE flag = 'x') AS x,
                   count(id) FILTER (WHERE flag = 'y') AS y,
                   count(id) FILTER (WHERE flag = 'z') AS z,
                   count(id) AS n
            FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6
            UNION ALL
            SELECT id, entity_id, slot, dim, label, NULL::text, avg(val),
                   count(id) FILTER (WHERE flag = 'x'),
                   count(id) FILTER (WHERE flag = 'y'),
                   count(id) FILTER (WHERE flag = 'z'),
                   count(id)
            FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4, 5
            UNION ALL
            SELECT id, entity_id, slot, dim, NULL::text, NULL::text, avg(val),
                   count(id) FILTER (WHERE flag = 'x'),
                   count(id) FILTER (WHERE flag = 'y'),
                   count(id) FILTER (WHERE flag = 'z'),
                   count(id)
            FROM expanded GROUP BY 1, 2, 3, 4
        )
        SELECT coalesce(label, 'overall') AS label, band, slot, dim, avg(v),
               sum(x) AS sx, sum(y) AS sy, sum(z) AS sz, sum(n) AS sn,
               count(DISTINCT id) AS nf, count(DISTINCT entity_id) AS ne,
               count(DISTINCT id) FILTER (WHERE v >= 8) AS hi,
               count(DISTINCT id) FILTER (WHERE v < 6) AS lo,
               count(DISTINCT id) FILTER (WHERE v > 6 AND v < 8) AS mid,
               count(DISTINCT id) FILTER (WHERE v <= 6) AS low
        FROM slots LEFT JOIN cells USING (slot) GROUP BY cells.label, band, slot, dim
    $q$, dim_expr);
    j jsonb;
    native jsonb;
    p jsonb;
    g jsonb;
    d int;
    k int;
    summaries regclass[] := ARRAY['monthly', 'coarse']::regclass[];
    blocks bigint;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    PERFORM set_config('sift.agg_force', CASE WHEN force THEN 'on' ELSE 'off' END, true);
    EXECUTE 'PREPARE candidate AS ' || q;
    FOR k IN 1..runs LOOP
        PERFORM sift._test_read_stats(true);
        blocks := (SELECT sum(pg_stat_get_xact_blocks_fetched(r)) FROM unnest(summaries) r);
        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) EXECUTE candidate' INTO j;
        blocks := (SELECT sum(pg_stat_get_xact_blocks_fetched(r)) FROM unnest(summaries) r) - blocks;
    END LOOP;
    EXECUTE 'CREATE TEMP TABLE got AS EXECUTE candidate';
    DEALLOCATE candidate;

    SET LOCAL sift.agg_force = off;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE wanted AS ' || q INTO native;
    IF jsonb_path_exists(native, 'strict $.** ? (exists(@."Custom Plan Provider") ||
        @."Index Name" == "facts_col" || @."Index Name" == "facts_scope" ||
        @."Index Name" == "monthly" || @."Index Name" == "coarse")')
       OR (SELECT count(DISTINCT slot) FROM wanted WHERE nf > 0) <> 2 THEN
        RAISE EXCEPTION 'Invalid reference for %', stage;
    END IF;
    SELECT count(*) INTO d FROM ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) x;
    IF d <> 0 THEN
        RAISE EXCEPTION 'Parity failed for %: % rows differ', stage, d;
    END IF;
    p := j #> '{0,Plan}';
    g := p #> '{Sift,Granules}';
    IF p->>'Custom Plan Provider' IS DISTINCT FROM 'Sift Two-Level Aggregate'
       OR p->>'Input Aggregate Count' IS DISTINCT FROM '3' THEN
        RAISE EXCEPTION 'Expected 3-arm Two-Level Aggregate for %', stage;
    END IF;
    INSERT INTO results VALUES (
        stage,
        d,
        coalesce(p->>'Scope Route', '') LIKE 'facts_scope%'
            AND coalesce((p->>'Scope Granules Kept')::int, 0) < coalesce((p->>'Scope Granules Total')::int, 0),
        coalesce((p->>'Streamed Arms')::int, 0),
        coalesce((p->>'Stored Preaggregate Arms')::int, 0),
        coalesce((g->>'Scanned')::int, 0),
        coalesce((g->>'Answered From Stored Aggregates')::int, 0),
        (SELECT max(value) FILTER (WHERE key = 'preagg_rollup_priced_pages') /
                nullif(max(value) FILTER (WHERE key = 'preagg_rollup_priced'), 0)
         FROM sift._test_read_stats()),
        blocks
    );
    DROP TABLE wanted, got;
END $$;

CALL pg_temp.probe('total_62d', 'NULL::jsonb');
CALL pg_temp.probe('region_62d', 'jsonb_build_object(''region'', e.region)');
CALL pg_temp.probe('region_62d_rescan', 'jsonb_build_object(''region'', e.region)', 2);
CALL pg_temp.probe('segment_62d', 'jsonb_build_object(''segment'', f.segment)');

-- Deletes + incremental maintenance still keep hybrid interior months active
DELETE FROM facts WHERE id IN (100, 1500, 3500, 6000);
SELECT sift.maintain('facts_col') IS NOT NULL AS col_maintained,
       sift.maintain('facts_scope') IS NOT NULL AS scope_maintained,
       sift.maintain('monthly') IS NOT NULL AS monthly_maintained,
       sift.maintain('coarse') IS NOT NULL AS coarse_maintained;

CALL pg_temp.probe('after_del_62d', 'jsonb_build_object(''region'', e.region)');
CALL pg_temp.probe('after_del_62d_force', 'jsonb_build_object(''region'', e.region)', 1, true);

SELECT r.stage,
       r.diff = 0 AS parity_ok,
       r.routed,
       r.streamed = 3 AS streamed_ok,
       CASE WHEN r.stage IN ('segment_62d', 'after_del_62d_force') THEN r.stored_arms = 0 ELSE r.stored_arms = 3 END AS stored_arms_ok,
       CASE WHEN r.stage = 'segment_62d' THEN r.stored = 0 WHEN r.stage = 'after_del_62d_force' THEN true ELSE r.stored > 0 END AS stored_grans_ok,
       r.raw > 0 AND r.raw <= (SELECT raw FROM results WHERE stage = 'total_62d') AS single_pass_raw_ok
FROM results r
ORDER BY r.stage;

-- A stored read is priced within a quarter of the summary pages its arms read: each arm reads the months the window holds whole
SELECT stage, abs(priced_pages - summary_blocks) * 4 <= summary_blocks AS priced_pages_read
FROM results WHERE stage = 'total_62d';

DROP SCHEMA two_hybrid_scope CASCADE;
RESET search_path;
DROP TABLE results;
DROP PROCEDURE pg_temp.probe(text, text, int, bool);
DROP EXTENSION pg_sift_test;
