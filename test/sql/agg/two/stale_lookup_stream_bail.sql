-- Stale list_lookup dependencies on a 3-arm Two-Level Aggregate:
-- 1. Unrelated rule updates must not run live lookup revalidation probes against a calendar-unusable summary.
-- 2. Referenced rule/entity updates must bail cleanly into 3-arm streaming (both on calendar-unusable and
--    calendar-aligned summaries) without 3x raw scans, while preserving the clean fully-covered stored fast path.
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

CREATE TEMP TABLE checks(stage text PRIMARY KEY, n int, diff int, streamed int, stored_arms int,
    raw int, stored int, probes bigint, touches bigint);

CREATE PROCEDURE pg_temp.probe(p_stage text, p_q_end date) LANGUAGE plpgsql AS $$
DECLARE
    q text := format($q$
        WITH chosen AS MATERIALIZED (
            SELECT * FROM dim_entity WHERE id IN (SELECT entity_id FROM dim_group_members WHERE gid = 1)
        ), slots(slot) AS (VALUES ('p'), ('q')), active AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, e.kind, f.doc, 'p'::text AS slot, NULL::jsonb AS axis
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE inactive IS NULL AND event_date BETWEEN '2010-01-01' AND '2010-01-31'
            UNION ALL
            SELECT f.id, f.entity_id, e.kind, f.doc, 'q'::text AS slot, NULL::jsonb AS axis
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE inactive IS NULL AND event_date BETWEEN '2010-02-01' AND %L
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
    $q$, p_q_end);
    j jsonb;
    p jsonb;
    g jsonb;
    d int;
    pr bigint;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE wanted AS ' || q INTO j;
    IF jsonb_path_exists(j, 'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name" == "facts_col")') THEN
        RAISE EXCEPTION 'Reference accelerated at %', p_stage;
    END IF;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    pr := pg_stat_get_xact_numscans('rule_key'::regclass);
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE got AS ' || q INTO j;
    pr := pg_stat_get_xact_numscans('rule_key'::regclass) - pr;
    SELECT count(*) INTO d FROM ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) x;
    IF d <> 0 THEN
        RAISE EXCEPTION 'Parity failed at %: % rows differ', p_stage, d;
    END IF;
    p := j #> '{0,Plan}';
    g := p #> '{Sift,Granules}';
    IF p->>'Custom Plan Provider' IS DISTINCT FROM 'Sift Two-Level Aggregate' OR g IS NULL THEN
        RAISE EXCEPTION 'Expected Sift Two-Level Aggregate at %', p_stage;
    END IF;
    INSERT INTO checks VALUES (
        p_stage,
        (SELECT count(*) FROM got),
        d,
        coalesce((p->>'Streamed Arms')::int, 0),
        coalesce((p->>'Stored Preaggregate Arms')::int, 0),
        (g->>'Scanned')::int,
        (g->>'Answered From Stored Aggregates')::int,
        pr,
        (p->>'Shared Hit Blocks')::bigint + (p->>'Shared Read Blocks')::bigint +
        (p->>'Local Hit Blocks')::bigint + (p->>'Local Read Blocks')::bigint
    );
    DROP TABLE wanted, got;
END $$;

-- Clean month-aligned window uses the stored preaggregate fast path.
CALL pg_temp.probe('aligned_clean', date '2010-02-28');

-- Non-month-aligned window across clean, unrelated rule update, related rule update, and entity update.
CALL pg_temp.probe('clean', date '2010-03-03');
UPDATE dim_rules SET label_a = 'unrelated' WHERE id = 8191;
CALL pg_temp.probe('unrelated_rule', date '2010-03-03');
UPDATE dim_rules SET label_a = 'new_a' WHERE id = 256;
CALL pg_temp.probe('related_rule', date '2010-03-03');
CALL pg_temp.probe('aligned_stale', date '2010-02-28');
UPDATE dim_entity SET kind = 'k3' WHERE id = 4;
CALL pg_temp.probe('entity_upd', date '2010-03-03');
DROP INDEX monthly;
CALL pg_temp.probe('no_index', date '2010-03-03');

SELECT stage,
       n > 0 AS non_empty,
       diff = 0 AS parity_ok,
       stored_arms = 3 AS stored_arms_ok,
       raw = 0 AS raw_zero,
       stored > 0 AS stored_ok,
       probes = 0 AS probes_zero
FROM checks
WHERE stage = 'aligned_clean';

SELECT c.stage,
       c.n > 0 AS non_empty,
       c.diff = 0 AS parity_ok,
       c.streamed = 3 AS streamed_ok,
       c.raw <= b.raw AS raw_ok,
       c.probes <= b.probes * 2 AS probes_ok,
       c.touches <= b.touches * 2 AS touches_ok
FROM checks c
CROSS JOIN (SELECT * FROM checks WHERE stage = 'no_index') b
WHERE c.stage IN ('clean', 'unrelated_rule', 'related_rule', 'entity_upd')
ORDER BY c.stage;

SELECT c.stage,
       c.n > 0 AS non_empty,
       c.diff = 0 AS parity_ok,
       c.streamed = 2 AS streamed_ok,
       c.raw <= b.raw AS raw_ok
FROM checks c
CROSS JOIN (SELECT * FROM checks WHERE stage = 'no_index') b
WHERE c.stage = 'aligned_stale';

DROP PROCEDURE pg_temp.probe(text, date);
DROP TABLE checks, facts, dim_rules, dim_group_members, dim_entity;
