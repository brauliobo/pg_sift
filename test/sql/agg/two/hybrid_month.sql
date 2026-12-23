-- Rolling windows with complete interior months (Aug, Nov) on a 3-arm Two-Level Aggregate over a selective star:
-- the month summaries cover the interior months, but folding them and streaming the boundary rows costs more
-- than one shared stream of the whole window, so all 3 arms stream it once and never open the summaries,
-- in both mixed (entity_id, event_date) and date-ordered (event_date, entity_id) layouts.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET maintenance_work_mem = '96MB';

CREATE SCHEMA two_hybrid_month;
SET search_path = two_hybrid_month, public;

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
VACUUM (FREEZE, ANALYZE) dim_entity, dim_group_members, dim_rules, facts;

CREATE INDEX entity_log ON dim_entity USING sift_col(id) WITH (track_changes = 'id');
CREATE INDEX rules_log ON dim_rules USING sift_col(id) WITH (track_changes = 'id');

CREATE TEMP TABLE metrics(
    stage text PRIMARY KEY, n int NOT NULL, diff int NOT NULL,
    streamed int NOT NULL, stored_arms int NOT NULL,
    raw int NOT NULL, stored int NOT NULL, groups bigint NOT NULL,
    probes bigint NOT NULL, touches int NOT NULL,
    monthly_scans bigint NOT NULL, coarse_scans bigint NOT NULL
);

CREATE PROCEDURE pg_temp.probe(stage text, lo date, hi date, lo2 date, hi2 date) LANGUAGE plpgsql AS $$
DECLARE
    q text := format($q$
        WITH chosen AS MATERIALIZED (
            SELECT * FROM dim_entity WHERE id IN (SELECT entity_id FROM dim_group_members WHERE gid = 1)
        ), slots(slot) AS (VALUES ('p'), ('q')), active AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, e.kind, f.doc, 'p'::text AS slot
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE inactive IS NULL AND event_date BETWEEN %1$L AND %2$L
            UNION ALL
            SELECT f.id, f.entity_id, e.kind, f.doc, 'q'::text AS slot
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE inactive IS NULL AND event_date BETWEEN %3$L AND %4$L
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
        SELECT slot, label, band, avg(v), sum(x) AS sx, sum(y) AS sy, sum(z) AS sz, sum(n) AS sn,
               count(DISTINCT id) AS nf, count(DISTINCT entity_id) AS ne,
               count(DISTINCT id) FILTER (WHERE v >= 8) AS hi,
               count(DISTINCT id) FILTER (WHERE v < 6) AS lo,
               count(DISTINCT id) FILTER (WHERE v > 6 AND v < 8) AS mid,
               count(DISTINCT id) FILTER (WHERE v <= 6) AS low
        FROM slots LEFT JOIN cells USING (slot) GROUP BY 1, 2, 3
    $q$, lo, hi, lo2, hi2);
    j jsonb;
    native jsonb;
    p jsonb;
    g jsonb;
    m oid := to_regclass('two_hybrid_month.monthly');
    c oid := to_regclass('two_hybrid_month.coarse');
    m_scans bigint;
    c_scans bigint;
    probes bigint;
    d int;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'PREPARE candidate AS ' || q;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) EXECUTE candidate' INTO j;
    m_scans := pg_stat_get_xact_numscans(m);
    c_scans := pg_stat_get_xact_numscans(c);
    probes := pg_stat_get_xact_numscans('rule_key'::regclass);
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) EXECUTE candidate' INTO j;
    m_scans := coalesce(pg_stat_get_xact_numscans(m) - m_scans, 0);
    c_scans := coalesce(pg_stat_get_xact_numscans(c) - c_scans, 0);
    probes := pg_stat_get_xact_numscans('rule_key'::regclass) - probes;
    EXECUTE 'CREATE TEMP TABLE got AS EXECUTE candidate';
    DEALLOCATE candidate;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE wanted AS ' || q INTO native;
    IF jsonb_path_exists(native, 'strict $.** ? (exists(@."Custom Plan Provider") ||
        @."Index Name" == "facts_col" || @."Index Name" == "monthly" || @."Index Name" == "coarse" ||
        @."Index Name" == "entity_log" || @."Index Name" == "rules_log")')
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
        RAISE EXCEPTION 'Expected three arms for %', stage;
    END IF;
    INSERT INTO metrics VALUES (
        stage,
        (SELECT count(*) FROM got),
        d,
        coalesce((p->>'Streamed Arms')::int, 0),
        coalesce((p->>'Stored Preaggregate Arms')::int, 0),
        (g->>'Scanned')::int,
        (g->>'Answered From Stored Aggregates')::int,
        (p->>'Intermediate Groups')::bigint,
        probes,
        (p->>'Shared Hit Blocks')::int + (p->>'Shared Read Blocks')::int,
        m_scans,
        c_scans
    );
    DROP TABLE wanted, got;
END $$;

CREATE PROCEDURE pg_temp.layout(sort_keys text) LANGUAGE plpgsql AS $$
BEGIN
    EXECUTE format($sql$
        CREATE INDEX facts_col ON facts USING sift_col(id, entity_id, event_date, doc, inactive)
        WITH (key_order = %L, time_slice = '1 year', preagg = 'off',
              paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}')
    $sql$, sort_keys);
END $$;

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

CALL pg_temp.layout('entity_id,event_date');
CALL pg_temp.probe('mixed_raw', '2010-07-15', '2010-09-14', '2010-10-15', '2010-12-15');
CALL pg_temp.probe('calendar_raw', '2010-08-01', '2010-08-31', '2010-11-01', '2010-11-30');
CALL pg_temp.summary('monthly', 'label,band');
CALL pg_temp.probe('mixed_one', '2010-07-15', '2010-09-14', '2010-10-15', '2010-12-15');
CALL pg_temp.summary('coarse', 'label');
CALL pg_temp.probe('mixed', '2010-07-15', '2010-09-14', '2010-10-15', '2010-12-15');
DROP INDEX coarse, monthly, facts_col;

CALL pg_temp.layout('event_date,entity_id');
CALL pg_temp.probe('ordered_raw', '2010-07-15', '2010-09-14', '2010-10-15', '2010-12-15');
CALL pg_temp.summary('monthly', 'label,band');
CALL pg_temp.summary('coarse', 'label');
CALL pg_temp.probe('ordered', '2010-07-15', '2010-09-14', '2010-10-15', '2010-12-15');

SELECT s.stage,
       s.n = 18 AND s.diff = 0 AS parity_ok,
       CASE s.stage WHEN 'ordered' THEN s.streamed = 3 AND s.stored_arms = 0
                    ELSE s.streamed = 3 AND s.stored_arms = 3 END AS streamed_arms,
       CASE s.stage WHEN 'ordered' THEN s.groups = b.groups
                    ELSE s.groups = b.groups - a.groups END AS window_groups_ok,
       s.probes <= b.probes AS probes_ok,
       s.raw = b.raw AS raw_ok,
       CASE s.stage WHEN 'ordered' THEN s.stored = 0 ELSE s.stored = 18 END AS stored_ok,
       CASE s.stage WHEN 'mixed' THEN s.monthly_scans = 1 AND s.coarse_scans = 1
                    WHEN 'mixed_one' THEN s.monthly_scans = 1 AND s.coarse_scans = 0
                    ELSE s.monthly_scans = 0 AND s.coarse_scans = 0 END AS summaries_unread,
       CASE s.stage WHEN 'mixed' THEN s.touches <= 81
                    WHEN 'mixed_one' THEN s.touches <= 98
                    ELSE s.touches <= b.touches + a.touches END AS buffers_ok
FROM metrics s
JOIN metrics b ON b.stage = CASE s.stage WHEN 'ordered' THEN 'ordered_raw' ELSE 'mixed_raw' END
CROSS JOIN metrics a
WHERE a.stage = 'calendar_raw'
  AND s.stage IN ('mixed_one', 'mixed', 'ordered')
ORDER BY s.stage;

DROP SCHEMA two_hybrid_month CASCADE;
RESET search_path;
DROP TABLE metrics;
DROP PROCEDURE pg_temp.layout(text), pg_temp.summary(text, text), pg_temp.probe(text, date, date, date, date);
