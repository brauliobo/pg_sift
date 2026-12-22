-- 4-arm rollup streaming with sift_preagg and narrow-before-wide lazy lookup cache sharing:
-- 1. Adding a daily list_lookup sift_preagg must not break 4-arm streaming when label_b is nullable.
-- 2. Narrow-before-wide arm order (arm3, arm2, arm1) must share the lazy lookup cache without doubling rule_key probes.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET maintenance_work_mem = '96MB';

CREATE TEMP TABLE dim_entity(id int PRIMARY KEY, kind text NOT NULL);
INSERT INTO dim_entity SELECT i, 'k' || (i % 4) FROM generate_series(0, 127) i;

CREATE TEMP TABLE dim_group_members(gid int, entity_id int, PRIMARY KEY(gid, entity_id));
INSERT INTO dim_group_members SELECT i / 4 % 4, i FROM generate_series(0, 127) i;

CREATE TEMP TABLE dim_rules(id int PRIMARY KEY, kind text, tag text, code text, label_a text, label_b text, ids int[]);
INSERT INTO dim_rules
SELECT i, 'k' || (i % 4), 't' || (i / 4 % 16), 'c' || (i / 64),
       'a' || (i / 4 % 4), CASE WHEN i / 4 % 11 <> 0 THEN 'b' || (i / 64 % 5) END, NULL
FROM generate_series(0, 16383) i;
CREATE UNIQUE INDEX rule_key ON dim_rules(kind, tag, code);

CREATE TEMP TABLE facts(id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL,
    zone int, doc jsonb, inactive timestamp);
INSERT INTO facts
SELECT i, i / 128,
       date '2010-01-01' + CASE WHEN i % 128 < 6 THEN 14 + (i % 128) / 2 * 10 + (i % 2) * 31 ELSE 100 + i % 128 END
         + CASE WHEN i >= 16338 THEN 365 ELSE 0 END,
       i % 3,
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('tag', 't' || (i % 16), 'code', 'c' || (i % 23), 'flag', 'x', 'val', i % 9),
           jsonb_build_object('tag', 't' || (i % 16), 'code', 'c' || (i % 23 + 1), 'flag', 'y', 'val', i % 9 + 1),
           jsonb_build_object('tag', 't' || (i % 16), 'code', 'c' || (i % 23 + 2), 'flag', 'z', 'val', i % 9 + 2)))
       || CASE WHEN i % 13 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb,
       NULL
FROM generate_series(0, 16383) i;
VACUUM (FREEZE, ANALYZE) dim_entity, dim_group_members, dim_rules, facts;

CREATE INDEX entity_log ON dim_entity USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX rules_log ON dim_rules USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX facts_col ON facts USING sift_col(id, entity_id, event_date, zone, doc, inactive)
    WITH (key_order = 'entity_id,event_date', time_slice = '1 year',
          paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}',
          preagg = 'off');

CREATE TEMP TABLE checks(stage text PRIMARY KEY, n int, diff int, provider text, arms int, streamed int,
    stored_arms int, raw int, stored int, probes bigint);

CREATE PROCEDURE pg_temp.probe(p_stage text, p_cells text) LANGUAGE plpgsql AS $$
DECLARE
    q text := format($q$
        WITH chosen AS MATERIALIZED (
            SELECT * FROM dim_entity WHERE id IN (SELECT entity_id FROM dim_group_members WHERE gid = 1)
        ), slots(slot) AS (VALUES ('p'), ('q')), active AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, e.kind, f.doc, 'p'::text AS slot, NULL::jsonb AS axis
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE inactive IS NULL AND event_date BETWEEN '2010-01-15' AND '2010-02-14'
            UNION ALL
            SELECT f.id, f.entity_id, e.kind, f.doc, 'q'::text AS slot, NULL::jsonb AS axis
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE inactive IS NULL AND event_date BETWEEN '2010-02-15' AND '2010-03-17'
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
        ), cells AS (%s)
        SELECT slot, axis, a, b, round(avg(v)::numeric, 6) AS avg_v,
               sum(x) AS sx, sum(y) AS sy, sum(z) AS sz, sum(n) AS sn,
               count(DISTINCT id) AS nf, count(DISTINCT entity_id) AS ne
        FROM slots LEFT JOIN cells USING (slot) GROUP BY 1, 2, 3, 4
    $q$, p_cells);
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
    INSERT INTO checks VALUES (
        p_stage,
        (SELECT count(*) FROM got),
        d,
        coalesce(p->>'Custom Plan Provider', p->>'Node Type'),
        (p->>'Input Aggregate Count')::int,
        coalesce((p->>'Streamed Arms')::int, 0),
        coalesce((p->>'Stored Preaggregate Arms')::int, 0),
        (g->>'Scanned')::int,
        (g->>'Answered From Stored Aggregates')::int,
        pr
    );
    DROP TABLE wanted, got;
END $$;

SELECT $$SELECT id,entity_id,slot,axis,a,b,avg(val) v,count(id) FILTER(WHERE flag='x') x,count(id) FILTER(WHERE flag='y') y,count(id) FILTER(WHERE flag='z') z,count(id) n FROM expanded WHERE a IS NOT NULL GROUP BY 1,2,3,4,5,6$$ AS arm1 \gset
SELECT $$SELECT id,entity_id,slot,axis,a,NULL::text AS b,avg(val) v,count(id) FILTER(WHERE flag='x') x,count(id) FILTER(WHERE flag='y') y,count(id) FILTER(WHERE flag='z') z,count(id) n FROM expanded WHERE a IS NOT NULL GROUP BY 1,2,3,4,5$$ AS arm2 \gset
SELECT $$SELECT id,entity_id,slot,axis,NULL::text AS a,NULL::text AS b,avg(val) v,count(id) FILTER(WHERE flag='x') x,count(id) FILTER(WHERE flag='y') y,count(id) FILTER(WHERE flag='z') z,count(id) n FROM expanded GROUP BY 1,2,3,4$$ AS arm3 \gset
SELECT $$SELECT id,entity_id,slot,axis,NULL::text AS a,b,avg(val) v,count(id) FILTER(WHERE flag='x') x,count(id) FILTER(WHERE flag='y') y,count(id) FILTER(WHERE flag='z') z,count(id) n FROM expanded WHERE b IS NOT NULL GROUP BY 1,2,3,4,6$$ AS arm4 \gset

CALL pg_temp.probe('base_123',  :'arm1' || ' UNION ALL ' || :'arm2' || ' UNION ALL ' || :'arm3');
CALL pg_temp.probe('base_321',  :'arm3' || ' UNION ALL ' || :'arm2' || ' UNION ALL ' || :'arm1');
CALL pg_temp.probe('base_1234', :'arm1' || ' UNION ALL ' || :'arm2' || ' UNION ALL ' || :'arm3' || ' UNION ALL ' || :'arm4');

SELECT $$entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label_a, label_b) $$ ||
       $$where COALESCE(ids, '{}'::integer[]) = '{}'::integer[] AND label_a IS NOT NULL bypass doc.fixed$$ AS lookup \gset

CREATE INDEX daily ON facts USING sift_preagg(entity_id, event_date)
    WITH (base = 'facts_col', unnest = 'doc.items', dims = 'label_a, label_b',
          measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
          element_enum = flag, list_lookup = :'lookup', granularity = granule)
    WHERE inactive IS NULL;

CALL pg_temp.probe('idx_123',  :'arm1' || ' UNION ALL ' || :'arm2' || ' UNION ALL ' || :'arm3');
CALL pg_temp.probe('idx_1234', :'arm1' || ' UNION ALL ' || :'arm2' || ' UNION ALL ' || :'arm3' || ' UNION ALL ' || :'arm4');

SELECT stage, n > 0 AS non_empty, diff = 0 AS parity_ok
FROM checks
ORDER BY stage;

SELECT i4.streamed + i4.stored_arms = 4 AND i4.streamed >= 3 AS arm4_streamed_ok,
       i4.raw <= b4.raw AS arm4_raw_ok,
       r3.probes <= b3.probes AS narrow_first_probes_ok,
       i3.streamed + i3.stored_arms = 3 AND i3.streamed >= 2 AS arm3_streamed_ok,
       i3.raw <= b3.raw AS arm3_raw_ok
FROM (SELECT * FROM checks WHERE stage = 'base_1234') b4
CROSS JOIN (SELECT * FROM checks WHERE stage = 'idx_1234') i4
CROSS JOIN (SELECT * FROM checks WHERE stage = 'base_123') b3
CROSS JOIN (SELECT * FROM checks WHERE stage = 'base_321') r3
CROSS JOIN (SELECT * FROM checks WHERE stage = 'idx_123') i3;

DROP PROCEDURE pg_temp.probe(text, text);
DROP TABLE checks, facts, dim_rules, dim_group_members, dim_entity;
