-- Serial two-level streaming must use StreamOuterPlan and the disjoint COUNT(DISTINCT id)
-- fast path when max_parallel_workers_per_gather = 0, eliminating tiered distinct-set memory
-- blowup on both text-spine and no-spine 3-arm rollup queries while keeping exact parity.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '64MB';
SET maintenance_work_mem = '96MB';

CREATE TEMP TABLE dim_entity (
    id int PRIMARY KEY,
    kind text NOT NULL
);
INSERT INTO dim_entity
SELECT i, 'k' || (i % 4)
FROM generate_series(1, 128) i;
CREATE INDEX dim_entity_col ON dim_entity USING sift_col (id, kind);

CREATE TEMP TABLE dim_group_members (
    gid int NOT NULL,
    entity_id int NOT NULL,
    PRIMARY KEY (gid, entity_id)
);
INSERT INTO dim_group_members
SELECT 1 + (i % 4), i
FROM generate_series(1, 128) i;

CREATE TEMP TABLE dim_rules (
    id int PRIMARY KEY,
    flags int[],
    kind text NOT NULL,
    tag text NOT NULL,
    code text NOT NULL,
    label text,
    band text
);
INSERT INTO dim_rules
SELECT i, NULL::int[], 'k' || (i % 4), 'tag_' || ((i / 4) % 8), 'code_' || ((i / 32) % 8),
       'lbl_' || ((i / 4) % 8), 'bnd_' || ((i / 32) % 8)
FROM generate_series(1, 256) i;
CREATE UNIQUE INDEX dim_rules_key ON dim_rules (kind, tag, code);

CREATE TEMP TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    event_date date NOT NULL,
    inactive timestamp,
    doc jsonb NOT NULL
);
INSERT INTO facts
SELECT
    i,
    1 + (i % 128),
    (date '2025-07-01' + ((i * 7) % 90))::date,
    NULL,
    jsonb_build_object(
        'items',
        jsonb_build_array(
            jsonb_build_object('tag', 'tag_' || (i % 8), 'code', 'code_' || (i % 8), 'flag', CASE WHEN i % 3 = 0 THEN 'x' WHEN i % 3 = 1 THEN 'y' ELSE 'z' END, 'val', (i % 10)::float8),
            jsonb_build_object('tag', 'tag_' || ((i + 1) % 8), 'code', 'code_' || ((i + 2) % 8), 'flag', CASE WHEN i % 2 = 0 THEN 'x' ELSE 'y' END, 'val', ((i + 2) % 10)::float8),
            jsonb_build_object('tag', 'tag_' || ((i + 2) % 8), 'code', 'code_' || ((i + 3) % 8), 'flag', 'x', 'val', ((i + 4) % 10)::float8),
            jsonb_build_object('tag', 'tag_' || ((i + 3) % 8), 'code', 'code_' || ((i + 4) % 8), 'flag', 'y', 'val', ((i + 6) % 10)::float8)
        )
    ) || CASE WHEN i % 512 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb
FROM generate_series(1, 8192) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, inactive, doc)
    WITH (
        key_order = 'entity_id, event_date',
        paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}'
    );

VACUUM (ANALYZE) dim_entity, dim_group_members, dim_rules, facts;

CREATE FUNCTION pg_temp.make_sql(with_spine boolean, with_distinct boolean) RETURNS text LANGUAGE sql IMMUTABLE AS $fn$
SELECT format($sql$
WITH chosen AS MATERIALIZED (
    SELECT id, kind
    FROM dim_entity
    WHERE id IN (SELECT entity_id FROM dim_group_members WHERE gid = 1)
),
slots(slot) AS (VALUES ('p'::text), ('q'::text), ('r'::text)),
active AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, e.kind, f.doc, 'p'::text AS slot
    FROM facts f JOIN chosen e ON e.id = f.entity_id
    WHERE f.inactive IS NULL AND f.event_date BETWEEN date '2025-08-15' AND date '2025-09-14'
    UNION ALL
    SELECT f.id, f.entity_id, e.kind, f.doc, 'q'::text AS slot
    FROM facts f JOIN chosen e ON e.id = f.entity_id
    WHERE f.inactive IS NULL AND f.event_date BETWEEN date '2025-07-15' AND date '2025-08-14'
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
SELECT slot, label, band, round(avg(v)::numeric, 6) AS avg_v,
       sum(x) AS sx, sum(y) AS sy, sum(z) AS sz, sum(n) AS sn,
       %1$s AS nf,
       count(DISTINCT entity_id) AS ne,
       %1$s FILTER (WHERE v >= 8) AS hi,
       %1$s FILTER (WHERE v < 6) AS lo,
       %1$s FILTER (WHERE v > 6 AND v < 8) AS mid,
       %1$s FILTER (WHERE v <= 6) AS low
FROM %2$s
GROUP BY 1, 2, 3
ORDER BY 1, 2 NULLS LAST, 3 NULLS LAST
$sql$,
    CASE WHEN with_distinct THEN 'count(DISTINCT id)' ELSE 'count(id)' END,
    CASE WHEN with_spine THEN 'slots LEFT JOIN cells USING (slot)' ELSE 'cells' END
);
$fn$;

CREATE TEMP TABLE results (
    case_name text PRIMARY KEY,
    non_empty boolean,
    parity_ok boolean,
    streamed_arms int,
    mem_bounded boolean
);

CREATE PROCEDURE pg_temp.check_case(p_name text, p_spine boolean) LANGUAGE plpgsql AS $$
DECLARE
    q_dist text := pg_temp.make_sql(p_spine, true);
    q_nodist text := pg_temp.make_sql(p_spine, false);
    has_sift_opt boolean := current_setting('server_version_num')::int >= 180000;
    explain_opts text := CASE WHEN has_sift_opt
        THEN 'ANALYZE, BUFFERS, TIMING OFF, SIFT, FORMAT JSON'
        ELSE 'ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON' END;
    j_pg jsonb;
    j_dist jsonb;
    j_nodist jsonb;
    d bigint;
    n_rows bigint;
    s_arms int;
    dist_mem bigint;
    nodist_mem bigint;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE wanted AS ' || q_dist INTO j_pg;
    IF jsonb_path_exists(j_pg, 'strict $.** ? (exists(@."Custom Plan Provider") || @."Index Name" == "facts_col")') THEN
        RAISE EXCEPTION 'Reference unexpectedly accelerated for %', p_name;
    END IF;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (' || explain_opts || ') CREATE TEMP TABLE got AS ' || q_dist INTO j_dist;
    EXECUTE 'EXPLAIN (' || explain_opts || ') ' || q_nodist INTO j_nodist;

    SELECT count(*) INTO n_rows FROM got;
    SELECT count(*) INTO d FROM ((TABLE wanted EXCEPT ALL TABLE got) UNION ALL (TABLE got EXCEPT ALL TABLE wanted)) x;

    WITH RECURSIVE nodes(n) AS (
        SELECT j_dist->0->'Plan'
        UNION ALL
        SELECT elem FROM nodes, LATERAL jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT
        COALESCE(MAX((n->>'Streamed Arms')::int), 0),
        COALESCE(MAX((n->'Sift'->'I/O and Memory'->>'Peak Memory')::bigint), 0)
    INTO s_arms, dist_mem
    FROM nodes WHERE n->>'Custom Plan Provider' = 'Sift Two-Level Aggregate';

    WITH RECURSIVE nodes(n) AS (
        SELECT j_nodist->0->'Plan'
        UNION ALL
        SELECT elem FROM nodes, LATERAL jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT COALESCE(MAX((n->'Sift'->'I/O and Memory'->>'Peak Memory')::bigint), 0)
    INTO nodist_mem
    FROM nodes WHERE n->>'Custom Plan Provider' = 'Sift Two-Level Aggregate';

    INSERT INTO results VALUES (
        p_name,
        n_rows > 0,
        d = 0,
        s_arms,
        CASE WHEN has_sift_opt THEN dist_mem > 0 AND dist_mem <= GREATEST(nodist_mem, 1) * 1.25 ELSE true END
    );

    DROP TABLE wanted, got;
END $$;

CALL pg_temp.check_case('text_spine', true);
CALL pg_temp.check_case('no_spine', false);

SELECT case_name, non_empty, parity_ok, streamed_arms, mem_bounded
FROM results
ORDER BY case_name;
