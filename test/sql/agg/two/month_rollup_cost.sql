-- Cost the complete 3-arm calendar rollup against one shared stream before opening payloads.
-- Stored summaries hold cells of every entity and a stored read decodes only the cell blocks of
-- the selected entities, so a selective star over few rows per entity streams the surviving rows
-- instead, while a star over more rows per entity reads the stored summaries. Share star state
-- across equivalent stars and reconcile candidate [cost] refusals with actually executed indexes.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET jit = off;
SET timezone = 'UTC';
SET sift.async_maintenance = off;
-- Compare cold stream vs stored summary buffers without cross-query lazy dim cache warming.
SET sift.backend_cache_kb = 0;

CREATE SCHEMA two_month_rollup_cost;
SET search_path = two_month_rollup_cost, public;

CREATE TABLE dim_entity(id int PRIMARY KEY, kind text NOT NULL);
INSERT INTO dim_entity SELECT i, 'k' || (i % 4) FROM generate_series(0, 251) i;

CREATE TABLE dim_group_members(gid int, entity_id int, PRIMARY KEY(gid, entity_id));
INSERT INTO dim_group_members SELECT i % 40, i FROM generate_series(0, 251) i;

CREATE TABLE dim_rules(id int PRIMARY KEY, kind text, tag text, code text, label text, band text, ids int[]);
INSERT INTO dim_rules
SELECT i, 'k' || (i % 4), 't' || (i / 4 % 16), 'c' || (i / 64),
       'a' || (i / 4 % 4), 'b' || (i / 64 % 5), NULL
FROM generate_series(0, 2047) i;
CREATE UNIQUE INDEX dim_rules_key ON dim_rules(kind, tag, code);

CREATE TABLE facts(id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL,
                   doc jsonb, inactive timestamp);
INSERT INTO facts
SELECT i, i / 65,
       (DATE '2010-07-01' + ((i % 6) * INTERVAL '1 month'))::date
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

CREATE PROCEDURE pg_temp.base() LANGUAGE sql AS $$
    CREATE INDEX facts_col ON facts USING sift_col(id, entity_id, event_date, doc, inactive)
        WITH (key_order = 'entity_id,event_date', time_slice = '1 year', preagg = 'off',
              paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}')
$$;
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
CALL pg_temp.base();

CREATE TEMP TABLE checks (
    stage text PRIMARY KEY,
    n int NOT NULL,
    diff int NOT NULL,
    streamed int NOT NULL,
    stored_arms int NOT NULL,
    raw int NOT NULL,
    stored int NOT NULL,
    touches bigint NOT NULL,
    monthly_scans bigint NOT NULL,
    coarse_scans bigint NOT NULL,
    cost_lines int NOT NULL,
    used_cost_lines int NOT NULL
);

CREATE PROCEDURE pg_temp.probe(stage text, lo date, hi date, lo2 date, hi2 date, wide boolean DEFAULT false) LANGUAGE plpgsql AS $$
DECLARE
    chosen_sql text := CASE WHEN wide
        THEN 'SELECT * FROM dim_entity'
        ELSE 'SELECT * FROM dim_entity WHERE id IN (SELECT entity_id FROM dim_group_members WHERE gid = 1)'
    END;
    q text := format($q$
        WITH chosen AS MATERIALIZED (%5$s),
        slots(slot) AS (VALUES ('p'), ('q')), active AS NOT MATERIALIZED (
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
        SELECT s.slot, c.label, c.band,
               round(avg(c.v)::numeric, 6) AS avg_v,
               coalesce(sum(c.x), 0) AS sx,
               coalesce(sum(c.y), 0) AS sy,
               coalesce(sum(c.z), 0) AS sz,
               count(DISTINCT c.id) AS nf,
               count(DISTINCT c.entity_id) AS ne
        FROM slots s LEFT JOIN cells c USING (slot)
        GROUP BY 1, 2, 3
    $q$, lo, hi, lo2, hi2, chosen_sql);
    pg18 boolean := current_setting('server_version_num')::int >= 180000;
    sift_opt text := CASE WHEN pg18 THEN ', SIFT' ELSE '' END;
    j jsonb;
    notes jsonb;
    p jsonb;
    g jsonb;
    native jsonb;
    d int;
    ms_oid regclass := to_regclass('monthly');
    cs_oid regclass := to_regclass('coarse');
    ms0 bigint := coalesce(pg_stat_get_xact_numscans(ms_oid), 0);
    cs0 bigint := coalesce(pg_stat_get_xact_numscans(cs_oid), 0);
    ms1 bigint;
    cs1 bigint;
    cl int := 0;
    ucl int := 0;
BEGIN
    SET LOCAL plan_cache_mode = force_generic_plan;
    EXECUTE 'PREPARE candidate AS ' || q;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON' || sift_opt || ') EXECUTE candidate' INTO j;
    notes := coalesce(j #> '{0,Sift Refusals}', '[]'::jsonb);
    ms0 := coalesce(pg_stat_get_xact_numscans(ms_oid), 0);
    cs0 := coalesce(pg_stat_get_xact_numscans(cs_oid), 0);
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON' || sift_opt || ') EXECUTE candidate' INTO j;
    ms1 := coalesce(pg_stat_get_xact_numscans(ms_oid), 0) - ms0;
    cs1 := coalesce(pg_stat_get_xact_numscans(cs_oid), 0) - cs0;
    EXECUTE 'CREATE TEMP TABLE got AS EXECUTE candidate';
    DEALLOCATE candidate;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE wanted AS ' || q INTO native;
    RESET sift.enable_agg;
    RESET sift.enable_scan;
    RESET sift.enable_col_scan;

    SELECT count(*) INTO d
    FROM ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) x;

    p := j #> '{0,Plan}';
    g := p #> '{Sift,Granules}';
    IF p->>'Custom Plan Provider' IS DISTINCT FROM 'Sift Two-Level Aggregate'
       OR (p->>'Input Aggregate Count')::int IS DISTINCT FROM 3 THEN
        RAISE EXCEPTION 'Expected 3-arm Sift Two-Level Aggregate at %, got %', stage, p->>'Custom Plan Provider';
    END IF;

    IF pg18 THEN
        SELECT count(*),
               count(*) FILTER (WHERE ((r->>'Candidate OID')::oid = ms_oid::oid AND ms1 > 0) OR
                                      ((r->>'Candidate OID')::oid = cs_oid::oid AND cs1 > 0))
        INTO cl, ucl
        FROM jsonb_array_elements(notes) r
        WHERE r->>'Slug' = 'cost' AND (r->>'Candidate OID')::oid IN (ms_oid::oid, cs_oid::oid);
    END IF;

    INSERT INTO checks VALUES (
        stage,
        (SELECT count(*) FROM got),
        d,
        coalesce((p->>'Streamed Arms')::int, 0),
        coalesce((p->>'Stored Preaggregate Arms')::int, 0),
        coalesce((g->>'Scanned')::int, 0),
        coalesce((g->>'Answered From Stored Aggregates')::int, 0),
        (p->>'Shared Hit Blocks')::bigint + (p->>'Shared Read Blocks')::bigint +
        (p->>'Local Hit Blocks')::bigint + (p->>'Local Read Blocks')::bigint,
        ms1,
        cs1,
        cl,
        ucl
    );
    DROP TABLE wanted, got;
END $$;

-- 1. No summaries (raw baseline).
CALL pg_temp.probe('calendar_raw', '2010-08-01', '2010-08-31', '2010-11-01', '2010-11-30', false);

-- 2. Single summary (monthly only).
CALL pg_temp.summary('monthly', 'label,band');
CALL pg_temp.probe('calendar_one', '2010-08-01', '2010-08-31', '2010-11-01', '2010-11-30', false);

-- 3. Two summaries (monthly + coarse) on selective calendar window + wide calendar window.
CALL pg_temp.summary('coarse', 'label');
CALL pg_temp.probe('calendar',     '2010-08-01', '2010-08-31', '2010-11-01', '2010-11-30', false);
CALL pg_temp.probe('wide_stored',  '2010-08-01', '2010-08-31', '2010-11-01', '2010-11-30', true);

-- 4. The same rows over half the entities: the stored read decodes only the selected entities' cells.
DROP INDEX coarse, monthly, facts_col;
UPDATE facts SET entity_id = id / 130;
VACUUM (FREEZE, ANALYZE) facts;
CALL pg_temp.base();
CALL pg_temp.probe('paired_raw',    '2010-08-01', '2010-08-31', '2010-11-01', '2010-11-30', false);
CALL pg_temp.summary('monthly', 'label,band');
CALL pg_temp.probe('paired_stored', '2010-08-01', '2010-08-31', '2010-11-01', '2010-11-30', false);

-- 5. The same rows over a quarter of the entities: each selected entity has four times the rows.
DROP INDEX monthly, facts_col;
UPDATE facts SET entity_id = id / 260;
VACUUM (FREEZE, ANALYZE) facts;
CALL pg_temp.base();
CALL pg_temp.probe('dense_raw',    '2010-08-01', '2010-08-31', '2010-11-01', '2010-11-30', false);
CALL pg_temp.summary('monthly', 'label,band');
CALL pg_temp.probe('dense_stored', '2010-08-01', '2010-08-31', '2010-11-01', '2010-11-30', false);

-- A selective star over few rows per entity streams them: the summary pages cost more to read.
-- From twice the rows per entity the stored summaries serve the window with fewer buffers.
SELECT s.stage,
       s.n > 0 AND s.diff = 0 AS parity_ok,
       s.monthly_scans <= 1 AND s.coarse_scans <= 1 AS shared_scan,
       CASE WHEN s.stage LIKE '%_stored'
            THEN s.stored_arms = 3 AND s.streamed = 0 AND s.raw = 0
            ELSE s.stored_arms = 0 AND s.streamed = 3 AND s.raw = r.raw END AS cost_route,
       CASE WHEN s.stage LIKE '%_stored' THEN s.touches < r.touches ELSE s.touches <= r.touches END AS buffers_ok,
       s.used_cost_lines = 0 AS diagnostics_ok
FROM checks s
JOIN checks r ON r.stage = CASE WHEN s.stage LIKE '%_stored' THEN replace(s.stage, '_stored', '_raw') ELSE 'calendar_raw' END
WHERE s.stage IN ('calendar_one', 'calendar', 'paired_stored', 'dense_stored')
ORDER BY s.stage;

-- Wide (all-entity) calendar window preserves the fully-covered stored fast path and has zero [cost] on used OIDs.
SELECT stage,
       n > 0 AND diff = 0 AS parity_ok,
       stored_arms = 3 AND streamed = 0 AND raw = 0 AND stored > 0 AS stored_fast_path,
       monthly_scans <= 1 AND coarse_scans <= 1 AS shared_scan,
       used_cost_lines = 0 AS diagnostics_ok
FROM checks
WHERE stage = 'wide_stored';

DROP SCHEMA two_month_rollup_cost CASCADE;
RESET search_path;
DROP TABLE checks;
DROP PROCEDURE pg_temp.probe(text, date, date, date, date, boolean), pg_temp.base(), pg_temp.summary(text, text);
