-- Stored calendar-month arms under a selective star decode only the cell blocks of the star's
-- entities: the cells of the other entities are skipped before decoding, with parity against
-- plain PostgreSQL.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET jit = off;
SET timezone = 'UTC';
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';

CREATE TEMP TABLE dim_entity(id int PRIMARY KEY, kind text NOT NULL);
INSERT INTO dim_entity SELECT i, 'k' || (i % 4) FROM generate_series(0, 63) i;

CREATE TEMP TABLE dim_group_members(gid int, entity_id int, PRIMARY KEY(gid, entity_id));
INSERT INTO dim_group_members SELECT i / 16, i FROM generate_series(0, 63) i;

CREATE TEMP TABLE dim_rules(id int PRIMARY KEY, kind text, tag text, code text, label text, band text, ids int[]);
INSERT INTO dim_rules
SELECT i, 'k' || (i % 4), 't' || (i / 4 % 16), 'c' || (i / 64), 'a' || (i / 4 % 4), 'b' || (i / 64 % 5), NULL
FROM generate_series(0, 2047) i;
CREATE UNIQUE INDEX dim_rules_key ON dim_rules(kind, tag, code);

CREATE TEMP TABLE facts(id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL,
                        doc jsonb, inactive timestamp);
INSERT INTO facts
SELECT i, i / 128, DATE '2010-07-01' + i % 183,
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('tag', 't' || (i % 4), 'code', 'c' || (i % 10), 'flag', 'x', 'val', i % 9),
           jsonb_build_object('tag', 't' || (i % 4), 'code', 'c' || (i % 10 + 1), 'flag', 'y', 'val', i % 9 + 1),
           jsonb_build_object('tag', 't' || (i % 4), 'code', 'c' || (i % 10 + 2), 'flag', 'z', 'val', i % 9 + 2)))
       || CASE WHEN i % 1024 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb,
       NULL
FROM generate_series(0, 8191) i;
VACUUM (FREEZE, ANALYZE) dim_entity, dim_group_members, dim_rules, facts;

CREATE INDEX entity_log ON dim_entity USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX rules_log ON dim_rules USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX facts_col ON facts USING sift_col(id, entity_id, event_date, doc, inactive)
    WITH (key_order = 'entity_id,event_date', time_slice = '1 year', preagg = 'off',
          paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}');
CREATE INDEX monthly ON facts USING sift_preagg(entity_id, date_trunc('month', event_date::timestamp))
    WITH (base = 'facts_col', unnest = 'doc.items', dims = 'label,band', granularity = part, element_enum = flag,
          measures = 'avg(val),count(val),buckets(val,6,8),per_fact',
          list_lookup = 'entity_id -> dim_entity(id,kind) | dim_rules(kind,tag=tag,code=code) -> (label,band) '
                        'where COALESCE(ids, ''{}''::integer[]) = ''{}''::integer[] AND label IS NOT NULL bypass doc.fixed')
    WHERE inactive IS NULL;

CREATE TEMP TABLE checks(stage text PRIMARY KEY, n int, diff int, stored_arms int, raw int, touches bigint, decoded bigint);

CREATE PROCEDURE pg_temp.probe(stage text, chosen_sql text) LANGUAGE plpgsql AS $$
DECLARE
    q text := format($q$
        WITH chosen AS MATERIALIZED (%s),
        slots(slot) AS (VALUES ('p'), ('q')), active AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, e.kind, f.doc, 'p'::text AS slot
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE inactive IS NULL AND event_date BETWEEN '2010-08-01' AND '2010-08-31'
            UNION ALL
            SELECT f.id, f.entity_id, e.kind, f.doc, 'q'::text AS slot
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE inactive IS NULL AND event_date BETWEEN '2010-11-01' AND '2010-11-30'
        ), expanded AS NOT MATERIALIZED (
            SELECT f.id, entity_id, slot,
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
            SELECT id, entity_id, slot, label, band, avg(val) AS v, count(id) FILTER (WHERE flag = 'x') AS x, count(id) AS n
            FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4, 5
            UNION ALL
            SELECT id, entity_id, slot, label, NULL::text, avg(val), count(id) FILTER (WHERE flag = 'x'), count(id)
            FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4
            UNION ALL
            SELECT id, entity_id, slot, NULL::text, NULL::text, avg(val), count(id) FILTER (WHERE flag = 'x'), count(id)
            FROM expanded GROUP BY 1, 2, 3
        )
        SELECT s.slot, c.label, c.band, round(avg(c.v)::numeric, 6) AS avg_v, coalesce(sum(c.x), 0) AS sx,
               coalesce(sum(c.n), 0) AS sn, count(DISTINCT c.id) AS nf, count(DISTINCT c.entity_id) AS ne
        FROM slots s LEFT JOIN cells c USING (slot)
        GROUP BY 1, 2, 3
    $q$, chosen_sql);
    j jsonb;
    p jsonb;
    d int;
BEGIN
    PERFORM set_config('sift.enable_agg', 'off', true),
            set_config('sift.enable_scan', 'off', true),
            set_config('sift.enable_col_scan', 'off', true);
    EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true),
            set_config('sift.enable_scan', 'on', true),
            set_config('sift.enable_col_scan', 'on', true);
    EXECUTE 'CREATE TEMP TABLE got AS ' || q;
    PERFORM sift._test_read_stats(true);
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO j;
    p := j #> '{0,Plan}';
    SELECT count(*) INTO d FROM ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) x;
    INSERT INTO checks VALUES (
        stage, (SELECT count(*) FROM got), d,
        coalesce((p->>'Stored Preaggregate Arms')::int, 0),
        coalesce((p #>> '{Sift,Granules,Scanned}')::int, 0),
        (p->>'Shared Hit Blocks')::bigint + (p->>'Shared Read Blocks')::bigint +
        (p->>'Local Hit Blocks')::bigint + (p->>'Local Read Blocks')::bigint,
        (SELECT value FROM sift._test_read_stats() WHERE key = 'preagg_soa_cells_decoded'));
    DROP TABLE wanted, got;
END $$;

CALL pg_temp.probe('all_entities', 'SELECT * FROM dim_entity');
CALL pg_temp.probe('star', 'SELECT * FROM dim_entity WHERE id IN (SELECT entity_id FROM dim_group_members WHERE gid = 1)');

-- Both read the stored summaries; the star decodes under half the cells the all-entity read decodes.
SELECT s.stage,
       s.n > 0 AND s.diff = 0 AS parity_ok,
       s.stored_arms = 3 AND s.raw = 0 AS stored_ok,
       CASE WHEN s.stage = 'star' THEN 2 * s.decoded < a.decoded ELSE s.decoded > 0 END AS decode_ok
FROM checks s JOIN checks a ON a.stage = 'all_entities'
ORDER BY s.stage;

DROP PROCEDURE pg_temp.probe(text, text);
DROP TABLE checks, facts, dim_rules, dim_group_members, dim_entity;
DROP EXTENSION pg_sift_test;
