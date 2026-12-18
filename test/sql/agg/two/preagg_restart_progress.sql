-- Restart-progress characterization for two-level preaggregate pulls:
-- 1. Clean stored fast path vs stale-only 3-arm streaming bailout (sync and async).
-- 2. Unflushed L0 sentinel row delivered before stale-lookup part granules (no missing or duplicated sentinel).
-- 3. Mixed windows: stale/data-rejected granule first vs clean granule first with granule-level preagg (sync and async).
-- 4. Shared cohort with non-leading preagg contribution and lead permanent_no_cube in both arm orders + L0 sentinel.
-- 5. Shared cohort rescan (loops = 2 via Nested Loop Left Join) preserving parity and work counts.
-- 6. Table AM (USING sift_table) pull without gran_bail hook.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET maintenance_work_mem = '96MB';

CREATE TEMP TABLE dim_entity(id int PRIMARY KEY, kind text NOT NULL);
INSERT INTO dim_entity SELECT i, 'k' || (i % 4) FROM generate_series(0, 63) i;

CREATE TEMP TABLE dim_group_members(gid int, entity_id int, PRIMARY KEY(gid, entity_id));
INSERT INTO dim_group_members SELECT i / 4 % 4, i FROM generate_series(0, 63) i;

CREATE TEMP TABLE dim_rules(id int PRIMARY KEY, kind text, tag text, code text, label_a text, label_b text, ids int[]);
INSERT INTO dim_rules
SELECT i, 'k' || (i % 4), 't' || (i / 4 % 16), 'c' || (i / 64), 'a' || (i / 4 % 4), 'b' || (i / 64 % 5), NULL
FROM generate_series(0, 8191) i;
CREATE UNIQUE INDEX rule_key ON dim_rules(kind, tag, code);

CREATE TEMP TABLE facts(id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL,
    zone int, doc jsonb, inactive timestamp);
INSERT INTO facts
SELECT i, i / 128,
       date '2010-01-01' + CASE WHEN i % 128 < 6 THEN 14 + (i % 128) / 2 * 10 + (i % 2) * 31 ELSE 100 + i % 128 END
         + CASE WHEN i >= 8155 THEN 365 ELSE 0 END,
       i % 3,
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('tag', 't' || (i % 16), 'code', 'c' || (i % 23), 'flag', 'x', 'val', i % 9),
           jsonb_build_object('tag', 't' || (i % 16), 'code', 'c' || (i % 23 + 1), 'flag', 'y', 'val', i % 9 + 1),
           jsonb_build_object('tag', 't' || (i % 16), 'code', 'c' || (i % 23 + 2), 'flag', 'z', 'val', i % 9 + 2)))
       || CASE WHEN i % 13 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb,
       NULL
FROM generate_series(0, 8191) i;
VACUUM (FREEZE, ANALYZE) dim_entity, dim_group_members, dim_rules, facts;

CREATE INDEX entity_log ON dim_entity USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX rules_log ON dim_rules USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX facts_col ON facts USING sift_col(id, entity_id, event_date, zone, doc, inactive)
    WITH (key_order = 'entity_id,event_date', time_slice = '1 year',
          paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}',
          preagg = 'off');

SELECT $$entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label_a, label_b) $$ ||
       $$where COALESCE(ids, '{}'::integer[]) = '{}'::integer[] AND label_a IS NOT NULL bypass doc.fixed$$ AS lookup \gset

CREATE INDEX monthly ON facts USING sift_preagg(entity_id, date_trunc('month', event_date::timestamp))
    WITH (base = 'facts_col', unnest = 'doc.items', dims = 'label_a, label_b',
          measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
          element_enum = flag, list_lookup = :'lookup', granularity = part)
    WHERE inactive IS NULL;

CREATE TEMP TABLE checks(
    stage text PRIMARY KEY,
    n int,
    diff int,
    provider text,
    streamed int,
    stored_arms int,
    raw int,
    stored int
);

CREATE PROCEDURE pg_temp.probe_3arm(p_stage text, p_workers int DEFAULT 0) LANGUAGE plpgsql AS $$
DECLARE
    q text := $q$
        WITH chosen AS MATERIALIZED (
            SELECT * FROM dim_entity WHERE id IN (SELECT entity_id FROM dim_group_members WHERE gid = 1)
        ), slots(slot) AS (VALUES ('p'), ('q')), active AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, e.kind, f.doc, 'p'::text AS slot, NULL::jsonb AS axis
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE inactive IS NULL AND event_date BETWEEN '2010-01-01' AND '2010-01-31'
            UNION ALL
            SELECT f.id, f.entity_id, e.kind, f.doc, 'q'::text AS slot, NULL::jsonb AS axis
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE inactive IS NULL AND event_date BETWEEN '2010-02-01' AND '2010-02-28'
        ), expanded AS NOT MATERIALIZED (
            SELECT f.id, entity_id, slot, axis,
                   CASE WHEN jsonb_exists(doc, 'fixed') THEN i.tag ELSE r.label_a END AS a,
                   CASE WHEN jsonb_exists(doc, 'fixed') THEN i.code ELSE r.label_b END AS b,
                   i.flag, i.val
            FROM active f CROSS JOIN LATERAL jsonb_to_recordset(doc['items']) i(tag text, code text, flag text, val float8)
            LEFT JOIN LATERAL (
                SELECT label_a, label_b FROM dim_rules m
                WHERE coalesce(ids, '{}'::int[]) = '{}'::int[] AND label_a IS NOT NULL
                  AND m.kind = f.kind AND m.tag = i.tag AND m.code = i.code
                  AND NOT jsonb_exists(doc, 'fixed')
                LIMIT 1
            ) r ON true
            WHERE i.val IS NOT NULL
        ), cells AS (
            SELECT id, entity_id, slot, axis, a, b, avg(val) AS v,
                   count(id) FILTER (WHERE flag = 'x') AS x,
                   count(id) FILTER (WHERE flag = 'y') AS y,
                   count(id) FILTER (WHERE flag = 'z') AS z,
                   count(id) AS n
            FROM expanded WHERE a IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6
            UNION ALL
            SELECT id, entity_id, slot, axis, a, NULL::text, avg(val),
                   count(id) FILTER (WHERE flag = 'x'),
                   count(id) FILTER (WHERE flag = 'y'),
                   count(id) FILTER (WHERE flag = 'z'),
                   count(id)
            FROM expanded WHERE a IS NOT NULL GROUP BY 1, 2, 3, 4, 5
            UNION ALL
            SELECT id, entity_id, slot, axis, NULL::text, NULL::text, avg(val),
                   count(id) FILTER (WHERE flag = 'x'),
                   count(id) FILTER (WHERE flag = 'y'),
                   count(id) FILTER (WHERE flag = 'z'),
                   count(id)
            FROM expanded GROUP BY 1, 2, 3, 4
        )
        SELECT slot, axis, a, b, round(avg(v)::numeric, 6) AS avg_v,
               sum(x) AS sx, sum(y) AS sy, sum(z) AS sz, sum(n) AS sn,
               count(DISTINCT id) AS nf, count(DISTINCT entity_id) AS ne
        FROM slots LEFT JOIN cells USING (slot) GROUP BY 1, 2, 3, 4
    $q$;
    j jsonb;
    p jsonb;
    g jsonb;
    d int;
BEGIN
    PERFORM set_config('max_parallel_workers_per_gather', p_workers::text, true);
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE got AS ' || q INTO j;
    SELECT count(*) INTO d FROM ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) x;
    p := j #> '{0,Plan}';
    g := p #> '{Sift,Granules}';
    INSERT INTO checks VALUES (
        p_stage,
        (SELECT count(*) FROM got),
        d,
        p->>'Custom Plan Provider',
        coalesce((p->>'Streamed Arms')::int, 0),
        coalesce((p->>'Stored Preaggregate Arms')::int, 0),
        coalesce((g->>'Scanned')::int, 0),
        coalesce((g->>'Answered From Stored Aggregates')::int, 0)
    );
    DROP TABLE wanted, got;
END $$;

-- 1. Clean stored preagg fast path (sync and async)
CALL pg_temp.probe_3arm('1_clean', 0);
CALL pg_temp.probe_3arm('1_clean_async', 2);

-- 2. Stale lookup only -> clean 3-arm streaming bailout (sync and async)
UPDATE dim_rules SET label_a = 'new_a' WHERE id = 256;
CALL pg_temp.probe_3arm('2_stale_only', 0);
CALL pg_temp.probe_3arm('2_stale_only_async', 2);

-- 3. Unflushed L0 sentinel row delivered before stale part granules
INSERT INTO facts VALUES (
    90001, 4, date '2010-01-15', 0,
    '{"fixed":true,"items":[{"tag":"sentinel_jan","code":"sc1","flag":"x","val":77777}]}'::jsonb,
    NULL
);
CALL pg_temp.probe_3arm('3a_l0_jan_stale', 0);
CALL pg_temp.probe_3arm('3a_l0_jan_stale_async', 2);

INSERT INTO facts VALUES (
    90002, 5, date '2010-02-15', 0,
    '{"fixed":true,"items":[{"tag":"sentinel_feb","code":"sc2","flag":"y","val":88888}]}'::jsonb,
    NULL
);
CALL pg_temp.probe_3arm('3b_l0_both_stale', 0);
CALL pg_temp.probe_3arm('3b_l0_both_stale_async', 2);

-- 4. Mixed window: data-rejected granule first vs clean granule first (granularity = granule)
DELETE FROM facts WHERE id IN (90001, 90002);
DROP INDEX monthly;
SET sift.test_limits = 'f2_granule_rows=128';

CREATE TEMP TABLE facts_mix_rej0(id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL,
    doc jsonb, inactive timestamp);
INSERT INTO facts_mix_rej0
SELECT i, i / 128, date '2010-01-01' + (i % 28),
       CASE WHEN i = 0 THEN '{"fixed":true,"items":[{"tag":"t0","flag":"x","val":5}]}'::jsonb
            ELSE jsonb_build_object('items', jsonb_build_array(
                jsonb_build_object('tag', 't' || ((i / 128) % 4), 'code', 'c0', 'flag', 'x', 'val', 1 + (i % 7))))
       END,
       NULL
FROM generate_series(0, 1023) i;
VACUUM (FREEZE, ANALYZE) facts_mix_rej0;
CREATE INDEX facts_mix_rej0_col ON facts_mix_rej0 USING sift_col(id, entity_id, event_date, doc, inactive)
    WITH (key_order = 'entity_id,event_date',
          paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}',
          preagg = 'off');
CREATE INDEX mix_rej0_gran ON facts_mix_rej0 USING sift_preagg(entity_id, date_trunc('month', event_date::timestamp))
    WITH (base = 'facts_mix_rej0_col', unnest = 'doc.items', dims = 'label_a, label_b',
          measures = 'avg(val), count(val), per_fact',
          element_enum = flag, list_lookup = :'lookup', granularity = granule)
    WHERE inactive IS NULL;

CREATE TEMP TABLE facts_mix_rej3(id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL,
    doc jsonb, inactive timestamp);
INSERT INTO facts_mix_rej3
SELECT i, i / 128, date '2010-01-01' + (i % 28),
       CASE WHEN i = 500 THEN '{"fixed":true,"items":[{"tag":"t0","flag":"x","val":5}]}'::jsonb
            ELSE jsonb_build_object('items', jsonb_build_array(
                jsonb_build_object('tag', 't' || ((i / 128) % 4), 'code', 'c0', 'flag', 'x', 'val', 1 + (i % 7))))
       END,
       NULL
FROM generate_series(0, 1023) i;
VACUUM (FREEZE, ANALYZE) facts_mix_rej3;
CREATE INDEX facts_mix_rej3_col ON facts_mix_rej3 USING sift_col(id, entity_id, event_date, doc, inactive)
    WITH (key_order = 'entity_id,event_date',
          paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}',
          preagg = 'off');
CREATE INDEX mix_rej3_gran ON facts_mix_rej3 USING sift_preagg(entity_id, date_trunc('month', event_date::timestamp))
    WITH (base = 'facts_mix_rej3_col', unnest = 'doc.items', dims = 'label_a, label_b',
          measures = 'avg(val), count(val), per_fact',
          element_enum = flag, list_lookup = :'lookup', granularity = granule)
    WHERE inactive IS NULL;

CREATE PROCEDURE pg_temp.probe_mix(p_stage text, p_tbl text, p_workers int DEFAULT 0) LANGUAGE plpgsql AS $$
DECLARE
    q text := format($q$
        WITH chosen AS MATERIALIZED (SELECT * FROM dim_entity WHERE id < 8),
        slots(slot) AS (VALUES ('p'), ('q')),
        active AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, e.kind, f.doc, 'p'::text AS slot
            FROM %I f JOIN chosen e ON e.id = f.entity_id
            WHERE f.inactive IS NULL AND f.event_date BETWEEN '2010-01-01' AND '2010-01-31'
            UNION ALL
            SELECT f.id, f.entity_id, e.kind, f.doc, 'q'::text AS slot
            FROM %I f JOIN chosen e ON e.id = f.entity_id
            WHERE f.inactive IS NULL AND f.event_date BETWEEN '2010-02-01' AND '2010-02-28'
        ), expanded AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, f.slot,
                   CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.label_a END AS a,
                   CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.code ELSE r.label_b END AS b,
                   i.flag, i.val
            FROM active f
            CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) i(tag text, code text, flag text, val float8)
            LEFT JOIN LATERAL (
                SELECT label_a, label_b FROM dim_rules m
                WHERE coalesce(ids, '{}'::int[]) = '{}'::int[] AND label_a IS NOT NULL
                  AND m.kind = f.kind AND m.tag = i.tag AND m.code = i.code
                  AND NOT jsonb_exists(f.doc, 'fixed')
                LIMIT 1
            ) r ON true
            WHERE i.val IS NOT NULL
        ), cells AS (
            SELECT id, entity_id, slot, a, b, avg(val) AS v, count(id) AS n
            FROM expanded WHERE a IS NOT NULL GROUP BY 1, 2, 3, 4, 5
            UNION ALL
            SELECT id, entity_id, slot, a, NULL::text, avg(val), count(id)
            FROM expanded WHERE a IS NOT NULL GROUP BY 1, 2, 3, 4
        )
        SELECT slot, a, b, round(avg(v)::numeric, 6) AS avg_v, sum(n) AS sn, count(DISTINCT id) AS nf
        FROM slots LEFT JOIN cells USING (slot) GROUP BY 1, 2, 3
    $q$, p_tbl, p_tbl);
    j jsonb;
    p jsonb;
    g jsonb;
    d int;
BEGIN
    PERFORM set_config('max_parallel_workers_per_gather', p_workers::text, true);
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE got AS ' || q INTO j;
    SELECT count(*) INTO d FROM ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) x;
    p := j #> '{0,Plan}';
    g := p #> '{Sift,Granules}';
    INSERT INTO checks VALUES (
        p_stage,
        (SELECT count(*) FROM got),
        d,
        p->>'Custom Plan Provider',
        coalesce((p->>'Streamed Arms')::int, 0),
        coalesce((p->>'Stored Preaggregate Arms')::int, 0),
        coalesce((g->>'Scanned')::int, 0),
        coalesce((g->>'Answered From Stored Aggregates')::int, 0)
    );
    DROP TABLE wanted, got;
END $$;

CALL pg_temp.probe_mix('4a_mix_rej0', 'facts_mix_rej0', 0);
CALL pg_temp.probe_mix('4a_mix_rej0_async', 'facts_mix_rej0', 2);
CALL pg_temp.probe_mix('4b_mix_rej3', 'facts_mix_rej3', 0);
CALL pg_temp.probe_mix('4b_mix_rej3_async', 'facts_mix_rej3', 2);
RESET sift.test_limits;

-- 5. Shared cohort: lead arm permanent_no_cube + non-leading arm contributes preagg (both orders) + L0 sentinel
CREATE TEMP TABLE facts_sh(id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, doc jsonb);
INSERT INTO facts_sh
SELECT i, i % 16, date '2010-01-01' + (i % 28),
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('tag', 't' || (i % 4), 'code', 'c' || (i % 5), 'val', 1 + (i % 9))))
FROM generate_series(1, 2048) i;
VACUUM (FREEZE, ANALYZE) facts_sh;
CREATE INDEX facts_sh_col ON facts_sh USING sift_col(id, entity_id, event_date, doc)
    WITH (key_order = 'entity_id,event_date',
          paths = 'doc.items[]{tag astext, code astext, val float8}',
          preagg = 'off');
CREATE INDEX sh_by_tag ON facts_sh USING sift_preagg(entity_id, date_trunc('month', event_date::timestamp))
    WITH (base = 'facts_sh_col', unnest = 'doc.items', dims = 'tag',
          measures = 'avg(val), count(val), per_fact', granularity = part);

INSERT INTO facts_sh VALUES (
    99999, 0, date '2010-01-10',
    '{"items":[{"tag":"t0","code":"c0","val":99999}]}'::jsonb
);

CREATE PROCEDURE pg_temp.probe_shared(p_stage text, p_nocube_first boolean) LANGUAGE plpgsql AS $$
DECLARE
    arm_code text := $a$
        SELECT id, 'code'::text AS grp, i.code AS k, avg(i.val) AS v, count(id) AS n
        FROM facts_sh f, LATERAL jsonb_to_recordset(f.doc['items']) i(tag text, code text, val float8)
        WHERE f.event_date BETWEEN '2010-01-01' AND '2010-01-31'
        GROUP BY 1, 2, 3
    $a$;
    arm_tag text := $b$
        SELECT id, 'tag'::text AS grp, i.tag AS k, avg(i.val) AS v, count(id) AS n
        FROM facts_sh f, LATERAL jsonb_to_recordset(f.doc['items']) i(tag text, code text, val float8)
        WHERE f.event_date BETWEEN '2010-01-01' AND '2010-01-31'
        GROUP BY 1, 2, 3
    $b$;
    q text := format(
        'WITH cells AS (%s UNION ALL %s) SELECT grp, k, round(avg(v)::numeric, 6) AS avg_v, sum(n) AS sn, count(DISTINCT id) AS nf FROM cells GROUP BY 1, 2',
        CASE WHEN p_nocube_first THEN arm_code ELSE arm_tag END,
        CASE WHEN p_nocube_first THEN arm_tag ELSE arm_code END
    );
    j jsonb;
    p jsonb;
    g jsonb;
    d int;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE got AS ' || q INTO j;
    SELECT count(*) INTO d FROM ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) x;
    p := j #> '{0,Plan}';
    g := p #> '{Sift,Granules}';
    INSERT INTO checks VALUES (
        p_stage,
        (SELECT count(*) FROM got),
        d,
        p->>'Custom Plan Provider',
        coalesce((p->>'Streamed Arms')::int, 0),
        coalesce((p->>'Stored Preaggregate Arms')::int, 0),
        coalesce((g->>'Scanned')::int, 0),
        coalesce((g->>'Answered From Stored Aggregates')::int, 0)
    );
    DROP TABLE wanted, got;
END $$;

CALL pg_temp.probe_shared('5a_shared_nocube_first', true);
CALL pg_temp.probe_shared('5b_shared_cube_first', false);

-- 5c. Shared cohort rescan (loops = 2 via Nested Loop Left Join)
CREATE PROCEDURE pg_temp.probe_shared_rescan(p_stage text) LANGUAGE plpgsql AS $$
DECLARE
    q text := $q$
        SELECT p.w, sub.grp, sub.k, sub.avg_v, sub.sn, sub.nf
        FROM (VALUES ('a', 1), ('b', 2)) AS p(w, n)
        LEFT JOIN (
            WITH cells AS (
                SELECT id, 'code'::text AS grp, i.code AS k, avg(i.val) AS v, count(id) AS n
                FROM facts_sh f, LATERAL jsonb_to_recordset(f.doc['items']) i(tag text, code text, val float8)
                WHERE f.event_date BETWEEN '2010-01-01' AND '2010-01-31'
                GROUP BY 1, 2, 3
                UNION ALL
                SELECT id, 'tag'::text AS grp, i.tag AS k, avg(i.val) AS v, count(id) AS n
                FROM facts_sh f, LATERAL jsonb_to_recordset(f.doc['items']) i(tag text, code text, val float8)
                WHERE f.event_date BETWEEN '2010-01-01' AND '2010-01-31'
                GROUP BY 1, 2, 3
            )
            SELECT grp, k, round(avg(v)::numeric, 6) AS avg_v, sum(n) AS sn, count(DISTINCT id) AS nf
            FROM cells GROUP BY 1, 2
        ) sub ON true
    $q$;
    j jsonb;
    c jsonb;
    d int;
BEGIN
    SET LOCAL enable_material = off;
    SET LOCAL enable_hashjoin = off;
    SET LOCAL enable_mergejoin = off;
    SET LOCAL join_collapse_limit = 1;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE got AS ' || q INTO j;
    SELECT count(*) INTO d FROM ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) x;
    c := jsonb_path_query_first(j, 'strict $.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
    IF c IS NULL OR (c->>'Actual Loops')::int <> 2 THEN
        RAISE EXCEPTION 'Expected rescanned Sift Two-Level Aggregate (loops=2), got %', c;
    END IF;
    INSERT INTO checks VALUES (
        p_stage,
        (SELECT count(*) FROM got),
        d,
        c->>'Custom Plan Provider',
        coalesce((c->>'Streamed Arms')::int, 0),
        coalesce((c->>'Stored Preaggregate Arms')::int, 0),
        1,
        coalesce((c->>'Pre-Aggregated Granules')::int, 0)
    );
    DROP TABLE wanted, got;
END $$;

CALL pg_temp.probe_shared_rescan('5c_shared_rescan');

-- 6. Table AM (USING sift_table) pull without gran_bail hook
CREATE TEMP TABLE facts_tbl(id int NOT NULL, entity_id int NOT NULL, event_date date NOT NULL, doc jsonb)
    USING sift_table;
SELECT sift.table_set_option('facts_tbl'::regclass, 'preagg', 'off') IS NOT NULL AS tbl_preagg_off;
SELECT sift.table_set_paths('facts_tbl', 'doc', 'doc.items[]{tag astext, code astext, val float8}') IS NOT NULL AS tbl_paths_set;
INSERT INTO facts_tbl
SELECT i, i % 16, date '2010-01-01' + (i % 28),
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('tag', 't' || (i % 4), 'code', 'c' || (i % 5), 'val', 1 + (i % 9))))
FROM generate_series(1, 2048) i;
VACUUM (FREEZE, ANALYZE) facts_tbl;
CREATE INDEX tbl_by_tag ON facts_tbl USING sift_preagg(entity_id, date_trunc('month', event_date::timestamp))
    WITH (unnest = 'doc.items', dims = 'tag',
          measures = 'avg(val), count(val), per_fact', granularity = part);

INSERT INTO facts_tbl VALUES (
    88888, 0, date '2010-01-12',
    '{"items":[{"tag":"t0","code":"c0","val":88888}]}'::jsonb
);

CREATE PROCEDURE pg_temp.probe_tbl(p_stage text) LANGUAGE plpgsql AS $$
DECLARE
    q text := $q$
        WITH cells AS (
            SELECT id, 'code'::text AS grp, i.code AS k, avg(i.val) AS v, count(id) AS n
            FROM facts_tbl f, LATERAL jsonb_to_recordset(f.doc['items']) i(tag text, code text, val float8)
            WHERE f.event_date BETWEEN '2010-01-01' AND '2010-01-31'
            GROUP BY 1, 2, 3
            UNION ALL
            SELECT id, 'tag'::text AS grp, i.tag AS k, avg(i.val) AS v, count(id) AS n
            FROM facts_tbl f, LATERAL jsonb_to_recordset(f.doc['items']) i(tag text, code text, val float8)
            WHERE f.event_date BETWEEN '2010-01-01' AND '2010-01-31'
            GROUP BY 1, 2, 3
        )
        SELECT grp, k, round(avg(v)::numeric, 6) AS avg_v, sum(n) AS sn, count(DISTINCT id) AS nf
        FROM cells GROUP BY 1, 2
    $q$;
    j jsonb;
    p jsonb;
    g jsonb;
    d int;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE got AS ' || q INTO j;
    SELECT count(*) INTO d FROM ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) x;
    p := j #> '{0,Plan}';
    g := p #> '{Sift,Granules}';
    INSERT INTO checks VALUES (
        p_stage,
        (SELECT count(*) FROM got),
        d,
        p->>'Custom Plan Provider',
        coalesce((p->>'Streamed Arms')::int, 0),
        coalesce((p->>'Stored Preaggregate Arms')::int, 0),
        coalesce((g->>'Scanned')::int, 0),
        coalesce((g->>'Answered From Stored Aggregates')::int, 0)
    );
    DROP TABLE wanted, got;
END $$;

CALL pg_temp.probe_tbl('6_table_pull_l0');

SELECT stage,
       n > 0 AS non_empty,
       diff = 0 AS parity_ok,
       provider = 'Sift Two-Level Aggregate' AS two_level_ok,
       streamed,
       stored_arms,
       raw > 0 AS has_raw,
       stored > 0 AS has_stored
FROM checks
ORDER BY stage;
