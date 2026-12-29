-- Item 16: static calendar/predicate pre-check before preagg ledger open and permanent_no_cube
-- arm propagation. On a rolling 30-day window spanning zero complete calendar months, monthly
-- sift_preagg indexes must be pruned from plan_layout before opening ledgers or lookup journals
-- (0 preagg blocks, 0 journal blocks, 0 stored opens), while calendar-aligned windows still use
-- stored preaggregates.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET jit = off;
SET timezone = 'UTC';
SET sift.async_maintenance = off;
-- Measure preagg ledger/journal I/O without cross-query persistent lazy dim cache journal checks.
SET sift.backend_cache_kb = 0;

CREATE SCHEMA two_prebail_ledger;
SET search_path = two_prebail_ledger, public;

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
INSERT INTO dim_group_members SELECT 1 + (i % 40), i FROM generate_series(1, 252) i;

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
CREATE UNIQUE INDEX dim_rules_key
    ON dim_rules (kind, tag, code);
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

CREATE PROCEDURE pg_temp.probe(stage text, lo1 date, hi1 date, lo2 date, hi2 date, wide boolean DEFAULT false) LANGUAGE plpgsql AS $$
DECLARE
    chosen_sql text := CASE WHEN wide
        THEN 'SELECT id, kind FROM dim_entity'
        ELSE 'SELECT id, kind FROM dim_entity WHERE id IN (SELECT entity_id FROM dim_group_members WHERE gid = 1)'
    END;
    q text := format($q$
        WITH chosen AS MATERIALIZED (%5$s),
        slots(slot) AS (VALUES ('p'::text), ('q'::text)),
        active AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, e.kind, f.doc, 'p'::text AS slot
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE f.inactive IS NULL AND f.event_date BETWEEN %1$L AND %2$L
            UNION ALL
            SELECT f.id, f.entity_id, e.kind, f.doc, 'q'::text AS slot
            FROM facts f JOIN chosen e ON e.id = f.entity_id
            WHERE f.inactive IS NULL AND f.event_date BETWEEN %3$L AND %4$L
        ),
        expanded AS NOT MATERIALIZED (
            SELECT f.id, f.entity_id, f.slot,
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
            SELECT id, entity_id, slot, label, band, avg(val) AS v,
                   count(id) FILTER (WHERE flag = 'x') AS x, count(id) AS n
            FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4, 5
            UNION ALL
            SELECT id, entity_id, slot, label, NULL::text, avg(val),
                   count(id) FILTER (WHERE flag = 'x'), count(id)
            FROM expanded WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4
            UNION ALL
            SELECT id, entity_id, slot, NULL::text, NULL::text, avg(val),
                   count(id) FILTER (WHERE flag = 'x'), count(id)
            FROM expanded GROUP BY 1, 2, 3
        )
        SELECT slot, label, band, round(avg(v)::numeric, 6) AS avg_v,
               sum(x) AS sx, sum(n) AS sn, count(DISTINCT id) AS nf
        FROM slots LEFT JOIN cells USING (slot)
        GROUP BY 1, 2, 3
    $q$, lo1, hi1, lo2, hi2, chosen_sql);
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

    p := j #> '{0,Plan}';
    IF p->>'Custom Plan Provider' IS DISTINCT FROM 'Sift Two-Level Aggregate'
       OR (p->>'Input Aggregate Count')::int IS DISTINCT FROM 3 THEN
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

CALL pg_temp.probe('rolling_30d', '2025-08-15', '2025-09-14', '2025-07-15', '2025-08-14', false);
CALL pg_temp.probe('aligned_wide', '2025-08-01', '2025-08-31', '2025-07-01', '2025-07-31', true);

SELECT stage,
       n > 0 AND diff = 0 AS parity_ok,
       CASE WHEN stage = 'rolling_30d'
            THEN streamed = 3 AND stored_arms = 0
            ELSE streamed = 0 AND stored_arms = 3
       END AS path_ok,
       CASE WHEN stage = 'rolling_30d'
            THEN preagg_blocks = 0 AND journal_blocks = 0
            ELSE true
       END AS zero_prebail_io
FROM checks
ORDER BY stage;

DROP SCHEMA two_prebail_ledger CASCADE;
RESET search_path;
DROP TABLE checks;
DROP PROCEDURE pg_temp.probe(text, date, date, date, date, boolean);
