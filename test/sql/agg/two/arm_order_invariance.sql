-- Reordering UNION ALL arms in a two-level rollup must produce the same
-- Sift Two-Level Aggregate plan, cost, streaming, probes and buffer touches
-- with exact parity against PostgreSQL.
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

CREATE TEMP TABLE checks(stage text PRIMARY KEY, n int, diff int, provider text, total_cost numeric,
    arms int, streamed int, raw int, probes bigint, touches bigint);

CREATE PROCEDURE pg_temp.probe(p_stage text, p_cells text, p_record boolean DEFAULT true) LANGUAGE plpgsql AS $$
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
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON' ||
            CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END ||
            ') CREATE TEMP TABLE got AS ' || q INTO j;
    pr := pg_stat_get_xact_numscans('rule_key'::regclass) - pr;
    SELECT count(*) INTO d FROM ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) x;
    IF d <> 0 THEN
        RAISE EXCEPTION 'Parity failed at %: % rows differ', p_stage, d;
    END IF;
    p := j #> '{0,Plan}';
    g := p #> '{Sift,Granules}';
    IF p_record THEN
        INSERT INTO checks VALUES (
            p_stage,
            (SELECT count(*) FROM got),
            d,
            coalesce(p->>'Custom Plan Provider', p->>'Node Type'),
            (p->>'Total Cost')::numeric,
            (p->>'Input Aggregate Count')::int,
            coalesce((p->>'Streamed Arms')::int, 0),
            (g->>'Scanned')::int,
            pr,
            (p->>'Shared Hit Blocks')::bigint + (p->>'Shared Read Blocks')::bigint +
            (p->>'Local Hit Blocks')::bigint + (p->>'Local Read Blocks')::bigint
        );
    END IF;
    DROP TABLE wanted, got;
END $$;

SELECT $$SELECT id,entity_id,slot,axis,a,b,avg(val) v,count(id) FILTER(WHERE flag='x') x,count(id) FILTER(WHERE flag='y') y,count(id) FILTER(WHERE flag='z') z,count(id) n FROM expanded WHERE a IS NOT NULL GROUP BY 1,2,3,4,5,6$$ AS arm1 \gset
SELECT $$SELECT id,entity_id,slot,axis,a,NULL::text AS b,avg(val) v,count(id) FILTER(WHERE flag='x') x,count(id) FILTER(WHERE flag='y') y,count(id) FILTER(WHERE flag='z') z,count(id) n FROM expanded WHERE a IS NOT NULL GROUP BY 1,2,3,4,5$$ AS arm2 \gset
SELECT $$SELECT id,entity_id,slot,axis,NULL::text AS a,NULL::text AS b,avg(val) v,count(id) FILTER(WHERE flag='x') x,count(id) FILTER(WHERE flag='y') y,count(id) FILTER(WHERE flag='z') z,count(id) n FROM expanded GROUP BY 1,2,3,4$$ AS arm3 \gset
SELECT $$SELECT id,entity_id,slot,axis,NULL::text AS a,b,avg(val) v,count(id) FILTER(WHERE flag='x') x,count(id) FILTER(WHERE flag='y') y,count(id) FILTER(WHERE flag='z') z,count(id) n FROM expanded WHERE b IS NOT NULL GROUP BY 1,2,3,4,6$$ AS arm4 \gset

-- Warm syscache/relcache so buffer touches reflect steady-state execution only.
CALL pg_temp.probe('warm', :'arm1' || ' UNION ALL ' || :'arm2' || ' UNION ALL ' || :'arm3', false);

CALL pg_temp.probe('base_123',  :'arm1' || ' UNION ALL ' || :'arm2' || ' UNION ALL ' || :'arm3');
CALL pg_temp.probe('base_321',  :'arm3' || ' UNION ALL ' || :'arm2' || ' UNION ALL ' || :'arm1');
CALL pg_temp.probe('base_231',  :'arm2' || ' UNION ALL ' || :'arm3' || ' UNION ALL ' || :'arm1');
CALL pg_temp.probe('base_1234', :'arm1' || ' UNION ALL ' || :'arm2' || ' UNION ALL ' || :'arm3' || ' UNION ALL ' || :'arm4');
CALL pg_temp.probe('base_3421', :'arm3' || ' UNION ALL ' || :'arm4' || ' UNION ALL ' || :'arm2' || ' UNION ALL ' || :'arm1');

SELECT stage, n > 0 AS non_empty, diff = 0 AS parity_ok, provider, arms, streamed
FROM checks
ORDER BY stage;

SELECT r3.provider = b3.provider AS ord321_provider_ok,
       r3.total_cost = b3.total_cost AS ord321_cost_ok,
       r3.streamed = b3.streamed AS ord321_streamed_ok,
       r3.raw = b3.raw AS ord321_raw_ok,
       r3.probes = b3.probes AS ord321_probes_ok,
       r3.touches = b3.touches AS ord321_touches_ok,
       m3.provider = b3.provider AS ord231_provider_ok,
       m3.total_cost = b3.total_cost AS ord231_cost_ok,
       m3.touches = b3.touches AS ord231_touches_ok,
       r4.provider = b4.provider AS ord3421_provider_ok,
       r4.total_cost = b4.total_cost AS ord3421_cost_ok,
       r4.streamed = b4.streamed AS ord3421_streamed_ok,
       r4.raw = b4.raw AS ord3421_raw_ok,
       r4.probes = b4.probes AS ord3421_probes_ok,
       r4.touches = b4.touches AS ord3421_touches_ok
FROM (SELECT * FROM checks WHERE stage = 'base_123') b3
CROSS JOIN (SELECT * FROM checks WHERE stage = 'base_321') r3
CROSS JOIN (SELECT * FROM checks WHERE stage = 'base_231') m3
CROSS JOIN (SELECT * FROM checks WHERE stage = 'base_1234') b4
CROSS JOIN (SELECT * FROM checks WHERE stage = 'base_3421') r4;

DROP PROCEDURE pg_temp.probe(text, text, boolean);
DROP TABLE checks, facts, dim_rules, dim_group_members, dim_entity;
