-- Group total and composition forms of a two-level aggregate on stored month summaries:
-- a lone total arm, keyed by nothing, by a joined dimension column or by a dimension jsonb member,
-- folds the complete interior month from stored summaries and streams only the boundary rows over
-- a 62-day window. A calendar-month window covered by stored summaries reads them instead of a
-- full raw stream, since the stream decodes every row at more CPU than a stored cube page.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET maintenance_work_mem = '96MB';

CREATE SCHEMA two_hybrid_forms;
SET search_path = two_hybrid_forms, public;

CREATE TABLE dim_entity(id int PRIMARY KEY, kind text NOT NULL);
INSERT INTO dim_entity SELECT i, 'k' || (i % 4) FROM generate_series(0, 251) i;

CREATE TABLE dim_group_members(gid int, entity_id int, PRIMARY KEY(gid, entity_id));
INSERT INTO dim_group_members SELECT i % 40, i FROM generate_series(0, 251) i;

CREATE TABLE dim_rules(id int PRIMARY KEY, kind text, tag text, code text, label text, band text, ids int[]);
INSERT INTO dim_rules
SELECT i, 'k' || (i % 4), 't' || (i / 4 % 16), 'c' || (i / 64),
       'a' || (i / 4 % 4), 'b' || (i / 64 % 5), NULL
FROM generate_series(0, 2047) i;
CREATE UNIQUE INDEX rule_key ON dim_rules(kind, tag, code);

CREATE TABLE facts(id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL,
    doc jsonb, inactive timestamp);
INSERT INTO facts
SELECT i, i / 65,
       (date '2010-07-01' + (i % 6) * interval '1 month')::date
         + (i / 6) % CASE WHEN i % 6 IN (2, 4) THEN 30 ELSE 31 END,
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('tag', 't' || (k % 4), 'code', 'c' || k, 'flag', 'x', 'val', i / 6 % 9),
           jsonb_build_object('tag', 't' || (k % 4), 'code', 'c' || (k + 1), 'flag', 'y', 'val', i / 6 % 9 + 1),
           jsonb_build_object('tag', 't' || (k % 4), 'code', 'c' || (k + 2), 'flag', 'z', 'val', i / 6 % 9 + 2)))
       || CASE WHEN i % 4096 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb,
       NULL
FROM generate_series(0, 16379) i
CROSS JOIN LATERAL (SELECT (i / 6) % (CASE WHEN i / 65 % 4 = 1 THEN 2 ELSE 10 END) AS k) codes;
CREATE INDEX by_day ON facts(event_date, entity_id);

ALTER TABLE dim_entity ADD COLUMN region text, ADD COLUMN attrs jsonb;
UPDATE dim_entity SET region = 'r' || (id % 3), attrs = jsonb_build_object('zone', 'z' || (id % 5));
VACUUM (FREEZE, ANALYZE) dim_entity, dim_group_members, dim_rules, facts;

CREATE INDEX entity_log ON dim_entity USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX rules_log ON dim_rules USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX facts_col ON facts USING sift_col(id, entity_id, event_date, doc, inactive)
WITH (key_order = 'entity_id,event_date', time_slice = '1 year', preagg = 'off',
      paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}');
CREATE PROCEDURE pg_temp.summary(idx text, dims text) LANGUAGE plpgsql AS $$
BEGIN
    EXECUTE format($sql$
        CREATE INDEX %I ON facts USING sift_preagg(entity_id, date_trunc('month', event_date::timestamp))
        WITH (base = 'facts_col', unnest = 'doc.items', dims = %L, granularity = part, element_enum = flag,
              measures = 'avg(val),count(val),buckets(val,6,8),per_fact',
              list_lookup = 'entity_id -> dim_entity(id,kind) | dim_rules(kind,tag=tag,code=code) -> (label,band) '
                            'where COALESCE(ids, ''{}''::integer[]) = ''{}''::integer[] AND label IS NOT NULL bypass doc.fixed')
        WHERE inactive IS NULL
    $sql$, idx, dims);
END $$;
CALL pg_temp.summary('monthly', 'label,band');
CALL pg_temp.summary('coarse', 'label');

CREATE TEMP TABLE metrics(stage text PRIMARY KEY, diff int NOT NULL, streamed int NOT NULL,
    stored_arms int NOT NULL, shape_refused bool NOT NULL);

CREATE PROCEDURE pg_temp.probe(stage text, dim_expr text, arms int, lo date, hi date, lo2 date, hi2 date) LANGUAGE plpgsql AS $$
DECLARE
    q text := format($q$
        WITH chosen AS MATERIALIZED (
            SELECT * FROM dim_entity WHERE id IN (SELECT entity_id FROM dim_group_members WHERE gid = 1)
        ), slots(slot) AS (VALUES ('p'), ('q')), active AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, e.kind, f.doc, 'p'::text AS slot, %1$s AS dim
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE inactive IS NULL AND event_date BETWEEN %2$L AND %3$L
            UNION ALL
            SELECT f.id, f.entity_id, e.kind, f.doc, 'q'::text AS slot, %1$s AS dim
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE inactive IS NULL AND event_date BETWEEN %4$L AND %5$L
        ), expanded AS NOT MATERIALIZED (
            SELECT f.id, entity_id, slot, dim,
                   CASE WHEN jsonb_exists(doc, 'fixed') THEN i.tag ELSE r.label END AS label, i.flag, i.val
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
            SELECT id, entity_id, slot, dim, NULL::text AS label, avg(val) AS v,
                   count(id) FILTER (WHERE flag = 'x') AS x, count(id) AS n
            FROM expanded GROUP BY 1, 2, 3, 4
            %6$s
        )
        SELECT coalesce(label, 'overall') AS label, slot, dim, avg(v), sum(x) AS sx, sum(n) AS sn,
               count(DISTINCT id) AS nf, count(DISTINCT entity_id) AS ne,
               count(DISTINCT id) FILTER (WHERE v >= 8) AS hi
        FROM slots LEFT JOIN cells USING (slot) GROUP BY cells.label, slot, dim
    $q$, dim_expr, lo, hi, lo2, hi2, CASE WHEN arms = 2 THEN $a$
            UNION ALL
            SELECT id, entity_id, slot, dim, label, avg(val), count(id) FILTER (WHERE flag = 'x'), count(id)
            FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4, 5 $a$ ELSE '' END);
    j jsonb;
    p jsonb;
    d int;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'PREPARE candidate AS ' || q;
    EXECUTE format('EXPLAIN (ANALYZE, BUFFERS, TIMING OFF%s, FORMAT JSON) EXECUTE candidate',
                   CASE WHEN current_setting('server_version_num')::int >= 180000 THEN ', SIFT' ELSE '' END) INTO j;
    EXECUTE 'CREATE TEMP TABLE got AS EXECUTE candidate';
    DEALLOCATE candidate;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;
    SELECT count(*) INTO d FROM ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) x;
    IF d <> 0 OR (SELECT count(DISTINCT slot) FROM wanted WHERE nf > 0) <> 2 THEN
        RAISE EXCEPTION 'Parity failed for %: % rows differ', stage, d;
    END IF;
    p := j #> '{0,Plan}';
    IF p->>'Custom Plan Provider' IS DISTINCT FROM 'Sift Two-Level Aggregate'
       OR p->>'Input Aggregate Count' IS DISTINCT FROM arms::text THEN
        RAISE EXCEPTION 'Expected a % arm Two-Level Aggregate for %', arms, stage;
    END IF;
    INSERT INTO metrics VALUES (
        stage, d,
        coalesce((p->>'Streamed Arms')::int, 0),
        coalesce((p->>'Stored Preaggregate Arms')::int, 0),
        jsonb_path_exists(j, 'strict $.**."Sift Refusals"[*] ? (@."Slug" == "derived_shape")'));
    DROP TABLE wanted, got;
END $$;

CALL pg_temp.probe('total_62d', 'NULL::jsonb', 1, '2010-07-15', '2010-09-14', '2010-10-15', '2010-12-15');
CALL pg_temp.probe('region_62d', 'jsonb_build_object(''region'', e.region)', 1, '2010-07-15', '2010-09-14', '2010-10-15', '2010-12-15');
CALL pg_temp.probe('zone_62d', 'jsonb_build_object(''zone'', e.attrs->>''zone'')', 1, '2010-07-15', '2010-09-14', '2010-10-15', '2010-12-15');
CALL pg_temp.probe('total_calendar', 'NULL::jsonb', 2, '2010-08-01', '2010-08-31', '2010-11-01', '2010-11-30');
CALL pg_temp.probe('region_calendar', 'jsonb_build_object(''region'', e.region)', 2, '2010-08-01', '2010-08-31', '2010-11-01', '2010-11-30');

SELECT stage, diff = 0 AS parity_ok,
       CASE WHEN stage LIKE '%_62d' THEN streamed = 1 AND stored_arms = 1 ELSE streamed = 0 AND stored_arms = 2 END AS stored_route_ok,
       NOT shape_refused AS shape_ok
FROM metrics ORDER BY stage;

DROP SCHEMA two_hybrid_forms CASCADE;
RESET search_path;
DROP TABLE metrics;
DROP PROCEDURE pg_temp.summary(text, text), pg_temp.probe(text, text, int, date, date, date, date);
