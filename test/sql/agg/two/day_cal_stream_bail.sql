-- Calendar-aligned month windows with day-level bucket grouping must not kill
-- 3-arm streaming against monthly stored preaggregates (both whole-part and
-- granule-level, and both VALUES-range and collapsed UNION ALL period shapes).
-- Monthly grouping on the same window must still use stored preaggregates.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET jit = off;
SET timezone = 'UTC';
SET sift.async_maintenance = off;

CREATE SCHEMA two_day_cal_stream_bail;
SET search_path = two_day_cal_stream_bail, public;

CREATE TABLE dim_entity (
    id int PRIMARY KEY,
    kind text NOT NULL
);
INSERT INTO dim_entity SELECT i, 'k' || (i % 4) FROM generate_series(1, 252) i;
CREATE INDEX dim_entity_col ON dim_entity USING sift_col (id, kind);

CREATE TABLE dim_group_members (
    gid int NOT NULL,
    entity_id int NOT NULL,
    PRIMARY KEY (gid, entity_id)
);
INSERT INTO dim_group_members SELECT 1 + (i % 20), i FROM generate_series(1, 252) i;

CREATE TABLE dim_rules (
    id int PRIMARY KEY,
    flags int[],
    kind text NOT NULL,
    tag text NOT NULL,
    code text NOT NULL,
    label text,
    band text
);
INSERT INTO dim_rules
SELECT i, NULL::int[], 'k' || (i % 4), 't' || ((i / 4) % 16), 'c' || ((i / 64) % 32),
       'lbl' || ((i / 4) % 4), 'bnd' || ((i / 64) % 8)
FROM generate_series(1, 2048) i;
CREATE UNIQUE INDEX dim_rules_expr_uniq
    ON dim_rules (COALESCE(flags, '{}'::int[]), kind, tag, code);
CREATE INDEX dim_rules_journal
    ON dim_rules USING sift_col (id) WITH (track_changes = id);

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    event_date date NOT NULL,
    inactive timestamp,
    doc jsonb NOT NULL
);
INSERT INTO facts
SELECT i,
       1 + (i % 252),
       (date '2025-05-01' + ((i * 5) % 150))::date,
       NULL,
       jsonb_build_object(
           'items',
           jsonb_build_array(
               jsonb_build_object('tag', 't' || (i % 8), 'code', 'c' || (i % 16),
                                  'flag', CASE WHEN i % 3 = 0 THEN 'x' ELSE 'y' END, 'val', (i % 10)::float8),
               jsonb_build_object('tag', 't' || ((i + 1) % 8), 'code', 'c' || ((i + 2) % 16),
                                  'flag', 'x', 'val', ((i + 3) % 10)::float8)
           )
       ) || CASE WHEN i % 4096 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb
FROM generate_series(1, 16384) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, inactive, doc)
    WITH (key_order = 'entity_id, event_date', preagg = 'off',
          paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}');

CREATE INDEX facts_lbl_preagg ON facts
    USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
    WITH (base = facts_col, unnest = 'doc.items', dims = label,
          measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
          element_enum = flag,
          list_lookup = 'entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label, band) where COALESCE(flags, ''{}''::int[]) = ''{}''::int[] AND label IS NOT NULL bypass doc.fixed',
          granularity = part)
    WHERE inactive IS NULL;

CREATE INDEX facts_pair_preagg ON facts
    USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
    WITH (base = facts_col, unnest = 'doc.items', dims = 'label, band',
          measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
          element_enum = flag,
          list_lookup = 'entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label, band) where COALESCE(flags, ''{}''::int[]) = ''{}''::int[] AND label IS NOT NULL bypass doc.fixed',
          granularity = part)
    WHERE inactive IS NULL;

VACUUM (FREEZE, ANALYZE) dim_entity, dim_group_members, dim_rules, facts;

CREATE TEMP TABLE checks (
    stage text PRIMARY KEY,
    n int NOT NULL,
    diff int NOT NULL,
    streamed int NOT NULL,
    stored_arms int NOT NULL,
    preagg_blocks bigint NOT NULL,
    journal_blocks bigint NOT NULL
);

CREATE PROCEDURE pg_temp.probe(stage text, grain text, use_union boolean, wide boolean DEFAULT false) LANGUAGE plpgsql AS $$
DECLARE
    chosen_sql text := CASE WHEN wide
        THEN 'SELECT id, kind FROM dim_entity'
        ELSE 'SELECT id, kind FROM dim_entity WHERE id IN (SELECT entity_id FROM dim_group_members WHERE gid = 1)'
    END;
    active_sql text := CASE WHEN use_union THEN format($u$
            SELECT f.id, f.entity_id, e.kind, f.doc,
                   date_trunc(%1$L, f.event_date)::date AS bucket,
                   'p'::text AS slot
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE f.inactive IS NULL AND f.event_date BETWEEN date '2025-08-01' AND date '2025-08-31'
            UNION ALL
            SELECT f.id, f.entity_id, e.kind, f.doc,
                   date_trunc(%1$L, f.event_date)::date AS bucket,
                   'q'::text AS slot
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE f.inactive IS NULL AND f.event_date BETWEEN date '2025-07-01' AND date '2025-07-31'
        $u$, grain)
        ELSE format($v$
            SELECT f.id, f.entity_id, e.kind, f.doc,
                   date_trunc(%1$L, f.event_date::timestamp)::date AS bucket,
                   p.slot
            FROM facts f
            JOIN chosen e ON e.id = f.entity_id
            JOIN (VALUES ('p'::text, date '2025-08-01', date '2025-08-31'),
                         ('q'::text, date '2025-07-01', date '2025-07-31')) p(slot, d_lo, d_hi)
              ON f.event_date BETWEEN p.d_lo AND p.d_hi
            WHERE f.inactive IS NULL
        $v$, grain)
    END;
    q text := format($q$
        WITH chosen AS MATERIALIZED (%1$s),
        slots(slot) AS (VALUES ('p'::text), ('q'::text)),
        active AS NOT MATERIALIZED (%2$s),
        expanded AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, f.slot, f.bucket,
                   CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.label END AS label,
                   CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.code ELSE r.band END AS band,
                   i.flag, i.val
            FROM active f
            CROSS JOIN LATERAL jsonb_to_recordset(f.doc['items']) AS i(tag text, code text, flag text, val float8)
            LEFT JOIN LATERAL (
                SELECT m.label, m.band
                FROM dim_rules m
                WHERE COALESCE(m.flags, '{}'::int[]) = '{}'::int[]
                  AND m.label IS NOT NULL
                  AND m.kind = f.kind
                  AND m.tag = i.tag
                  AND m.code = i.code
                  AND NOT jsonb_exists(f.doc, 'fixed')
                LIMIT 1
            ) r ON true
            WHERE i.val IS NOT NULL
        ),
        cells AS (
            SELECT id, entity_id, slot, bucket, label, band, avg(val) AS v,
                   count(id) FILTER (WHERE flag = 'x') AS x, count(id) AS n
            FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6
            UNION ALL
            SELECT id, entity_id, slot, bucket, label, NULL::text, avg(val),
                   count(id) FILTER (WHERE flag = 'x'), count(id)
            FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4, 5
            UNION ALL
            SELECT id, entity_id, slot, bucket, NULL::text, NULL::text, avg(val),
                   count(id) FILTER (WHERE flag = 'x'), count(id)
            FROM expanded GROUP BY 1, 2, 3, 4
        )
        SELECT slot, bucket, label, band, round(avg(v)::numeric, 6) AS avg_v,
               sum(x) AS sx, sum(n) AS sn, count(DISTINCT id) AS nf
        FROM slots LEFT JOIN cells USING (slot)
        GROUP BY 1, 2, 3, 4
    $q$, chosen_sql, active_sql);
    p1 oid := 'facts_lbl_preagg'::regclass;
    p2 oid := 'facts_pair_preagg'::regclass;
    jr oid := 'dim_rules_journal'::regclass;
    b1 bigint;
    b2 bigint;
    bj bigint;
    pb bigint;
    jb bigint;
    j jsonb;
    p jsonb;
    d int;
BEGIN
    SET LOCAL plan_cache_mode = force_generic_plan;
    EXECUTE 'PREPARE q_probe AS ' || q;
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) EXECUTE q_probe' INTO j;

    b1 := pg_stat_get_xact_blocks_fetched(p1);
    b2 := pg_stat_get_xact_blocks_fetched(p2);
    bj := pg_stat_get_xact_blocks_fetched(jr);
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) EXECUTE q_probe' INTO j;
    pb := (pg_stat_get_xact_blocks_fetched(p1) - b1) + (pg_stat_get_xact_blocks_fetched(p2) - b2);
    jb := pg_stat_get_xact_blocks_fetched(jr) - bj;

    EXECUTE 'CREATE TEMP TABLE got AS EXECUTE q_probe';
    DEALLOCATE q_probe;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE wanted AS ' || q;
    RESET sift.enable_agg;
    RESET sift.enable_scan;
    RESET sift.enable_col_scan;

    SELECT count(*) INTO d
    FROM ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) x;

    WITH RECURSIVE nodes(n) AS (
        SELECT j #> '{0,Plan}'
        UNION ALL
        SELECT elem FROM nodes, LATERAL jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT n INTO p
    FROM nodes
    WHERE n->>'Custom Plan Provider' = 'Sift Two-Level Aggregate'
    LIMIT 1;

    IF p IS NULL OR (p->>'Input Aggregate Count')::int IS DISTINCT FROM 3 THEN
        RAISE EXCEPTION 'Expected 3-arm Sift Two-Level Aggregate at %', stage;
    END IF;

    INSERT INTO checks VALUES (
        stage,
        (SELECT count(*) FROM got),
        d,
        coalesce((p->>'Streamed Arms')::int, 0),
        coalesce((p->>'Stored Preaggregate Arms')::int, 0),
        pb,
        jb
    );
    DROP TABLE wanted, got;
END $$;

-- Whole-part monthly preaggregates: day grouping (both UNION ALL and VALUES range)
-- must bail cleanly into 3-arm streaming; month grouping must use stored cubes.
CALL pg_temp.probe('union_day_cal', 'day', true, false);
CALL pg_temp.probe('part_day_cal', 'day', false, false);
CALL pg_temp.probe('part_month_cal', 'month', false, true);

-- Granule-level monthly preaggregates: day grouping on a calendar-aligned month
-- window must still mark the coarser-grain cube incompatible and stream all 3 arms.
DROP INDEX facts_lbl_preagg, facts_pair_preagg;
CREATE INDEX facts_lbl_preagg ON facts
    USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
    WITH (base = facts_col, unnest = 'doc.items', dims = label,
          measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
          element_enum = flag,
          list_lookup = 'entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label, band) where COALESCE(flags, ''{}''::int[]) = ''{}''::int[] AND label IS NOT NULL bypass doc.fixed',
          granularity = granule)
    WHERE inactive IS NULL;

CREATE INDEX facts_pair_preagg ON facts
    USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
    WITH (base = facts_col, unnest = 'doc.items', dims = 'label, band',
          measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
          element_enum = flag,
          list_lookup = 'entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label, band) where COALESCE(flags, ''{}''::int[]) = ''{}''::int[] AND label IS NOT NULL bypass doc.fixed',
          granularity = granule)
    WHERE inactive IS NULL;

CALL pg_temp.probe('gran_day_cal', 'day', false, false);

SELECT stage,
       n > 0 AND diff = 0 AS parity_ok,
       CASE WHEN stage = 'part_month_cal'
            THEN streamed = 0 AND stored_arms = 3
            ELSE streamed = 3 AND stored_arms = 0
       END AS path_ok,
       CASE WHEN stage IN ('part_day_cal', 'union_day_cal')
            THEN preagg_blocks = 0
            ELSE true
       END AS zero_preagg_io
FROM checks
ORDER BY stage;

DROP SCHEMA two_day_cal_stream_bail CASCADE;
RESET search_path;
DROP TABLE checks;
DROP PROCEDURE pg_temp.probe(text, text, boolean, boolean);
