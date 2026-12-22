-- Regression test: when sift_two_cohort_worth_stored() returns false and clears
-- stored_arms = NIL in src/agg/two/plan.c:build_two_path(), startup, richest,
-- richest_rows, and fold_cells must be repriced using TWO_ARM_RAW so Sift
-- Two-Level Aggregate does not advertise a phantom stored-preagg cost on short
-- windows (while still using stored preaggregates on wide windows).

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET client_min_messages = warning;
SET sift.progress_notices = off;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE ents (
    id int4 PRIMARY KEY,
    kind text NOT NULL,
    c1 text NOT NULL
);

CREATE TABLE mem1 (
    scope_id int4 NOT NULL,
    ent_id int4 NOT NULL,
    c2 timestamptz
);
CREATE UNIQUE INDEX mem1_active_pairs ON mem1 (scope_id, ent_id) WHERE c2 IS NULL;

CREATE TABLE maps (
    id int4 PRIMARY KEY,
    c3 int4[] NOT NULL DEFAULT '{}',
    kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    out_k1 text,
    out_k2 text
);
CREATE INDEX maps_lookup_idx ON maps (kind, k1, k2);

CREATE TABLE facts (
    id int8 PRIMARY KEY,
    ent_id int4 NOT NULL,
    c1 int4 NOT NULL,
    dt date NOT NULL,
    c4 text NOT NULL,
    c2 timestamptz,
    doc jsonb NOT NULL
);

INSERT INTO ents (id, kind, c1)
SELECT g, 'k' || (g % 2), 'C1'
FROM generate_series(1, 400) g;

INSERT INTO mem1 (scope_id, ent_id, c2)
SELECT 1, g, NULL
FROM generate_series(1, 400) g
WHERE g % 20 = 0;

INSERT INTO mem1 (scope_id, ent_id, c2)
SELECT 2, g, NULL
FROM generate_series(1, 360) g;

INSERT INTO maps (id, c3, kind, k1, k2, out_k1, out_k2) VALUES
    (1, '{}', 'k0', 'c1', 's1', 'g1', 'sub1'),
    (2, '{}', 'k0', 'c1', 's2', 'g1', 'sub2'),
    (3, '{}', 'k0', 'c2', 's1', 'g2', 'sub2'),
    (4, '{}', 'k1', 'c1', 's1', 'g1', 'sub1'),
    (5, '{}', 'k1', 'c1', 's2', 'g1', 'sub2'),
    (6, '{}', 'k1', 'c2', 's1', 'g2', 'sub2');

INSERT INTO facts (id, ent_id, c1, dt, c4, c2, doc)
SELECT
    g,
    ((g - 1) % 400) + 1,
    1,
    DATE '2026-01-01' + (((g - 1) / 400) * 4),
    'p' || (g % 2),
    NULL,
    jsonb_build_object(
        'mapped', (g % 2 = 0),
        'items', jsonb_build_array(
            jsonb_build_object('k1', 'c1', 'k2', 's1', 'tag', 'pos', 'val', 8.5),
            jsonb_build_object('k1', 'c1', 'k2', 's2', 'tag', 'neg', 'val', 4.5),
            jsonb_build_object('k1', 'c2', 'k2', 's1', 'tag', 'neu', 'val', 7.0)
        )
    )
FROM generate_series(1, 36000) g;

CREATE INDEX facts_ent_dt_bt ON facts (ent_id, dt) WHERE c2 IS NULL;
CREATE INDEX ents_col ON ents USING sift_col (id, kind, c1) WITH (track_changes = id);
CREATE INDEX maps_col ON maps USING sift_col (id, c3, kind, k1, k2, out_k1, out_k2) WITH (track_changes = id);
CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, c1, dt, c4, c2, doc)
WITH (
    key_order = 'ent_id, dt',
    paths = 'doc.mapped astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
    preagg = basic
);
CREATE INDEX scope_a ON facts USING sift_scope (ent_id, dt)
WITH (
    base = col_idx,
    pairs = 'mem1(ent_id, scope_id) using mem1_active_pairs'
) WHERE c2 IS NULL;

VACUUM ANALYZE ents, mem1, maps, facts;

CREATE TEMP TABLE results (
    label text PRIMARY KEY,
    top_cost numeric,
    two_cost numeric,
    stored_arms int,
    streamed_arms int,
    parity_diffs int
);

CREATE FUNCTION pg_temp.run_window(label text, sid int, d1_lo date, d1_hi date, d2_lo date, d2_hi date)
RETURNS void LANGUAGE plpgsql AS $$
DECLARE
    q text := format($q$
        WITH sel_ents AS MATERIALIZED (
            SELECT e.id, e.kind FROM ents e
            WHERE e.id IN (SELECT m.ent_id FROM mem1 m WHERE m.c2 IS NULL AND m.scope_id = %s)
        ),
        periods AS (
            SELECT * FROM (VALUES ('p1'), ('p2')) AS p(period)
        ),
        f_rows AS NOT MATERIALIZED (
            SELECT f.id, f.ent_id, f.doc, 'p1'::text AS bperiod, e.kind
            FROM facts f JOIN sel_ents e ON e.id = f.ent_id
            WHERE f.c2 IS NULL AND f.dt >= %L AND f.dt <= %L
            UNION ALL
            SELECT f.id, f.ent_id, f.doc, 'p2'::text AS bperiod, e.kind
            FROM facts f JOIN sel_ents e ON e.id = f.ent_id
            WHERE f.c2 IS NULL AND f.dt >= %L AND f.dt <= %L
        ),
        mapped_items AS NOT MATERIALIZED (
            SELECT f.id, f.ent_id, f.bperiod, mi.out_k1, mi.out_k2, mi.tag, mi.val
            FROM f_rows f
            INNER JOIN LATERAL (
                SELECT
                    CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_k1 ELSE rm.out_k1 END AS out_k1,
                    CASE WHEN jsonb_exists(f.doc, 'mapped') THEN it.src_k2 ELSE rm.out_k2 END AS out_k2,
                    it.tag, it.val
                FROM LATERAL (
                    SELECT k1 AS src_k1, k2 AS src_k2, tag, val
                    FROM jsonb_to_recordset(f.doc['items']) AS it(k1 text, k2 text, tag text, val float8)
                    WHERE it.val IS NOT NULL
                ) AS it
                LEFT JOIN LATERAL (
                    SELECT mp.out_k1, mp.out_k2 FROM maps mp
                    WHERE COALESCE(mp.c3, '{}'::integer[]) = '{}'::integer[]
                      AND mp.out_k1 IS NOT NULL
                      AND mp.kind = f.kind
                      AND mp.k1 = it.src_k1
                      AND mp.k2 = it.src_k2
                      AND NOT jsonb_exists(f.doc, 'mapped')
                    LIMIT 1
                ) AS rm ON true
            ) AS mi ON true
        ),
        two_arms AS (
            SELECT id, ent_id, bperiod, out_k1, out_k2, avg(val) AS val,
                   count(id) FILTER (WHERE tag = 'pos') AS pos_c,
                   count(id) FILTER (WHERE tag = 'neg') AS neg_c,
                   count(id) FILTER (WHERE tag = 'neu') AS neu_c,
                   count(id) AS items_c
            FROM mapped_items WHERE out_k1 IS NOT NULL
            GROUP BY id, ent_id, bperiod, out_k1, out_k2
            UNION ALL
            SELECT id, ent_id, bperiod, out_k1, NULL::text AS out_k2, avg(val) AS val,
                   count(id) FILTER (WHERE tag = 'pos') AS pos_c,
                   count(id) FILTER (WHERE tag = 'neg') AS neg_c,
                   count(id) FILTER (WHERE tag = 'neu') AS neu_c,
                   count(id) AS items_c
            FROM mapped_items WHERE out_k1 IS NOT NULL
            GROUP BY id, ent_id, bperiod, out_k1
            UNION ALL
            SELECT id, ent_id, bperiod, NULL::text AS out_k1, NULL::text AS out_k2, avg(val) AS val,
                   count(id) FILTER (WHERE tag = 'pos') AS pos_c,
                   count(id) FILTER (WHERE tag = 'neg') AS neg_c,
                   count(id) FILTER (WHERE tag = 'neu') AS neu_c,
                   count(id) AS items_c
            FROM mapped_items
            GROUP BY id, ent_id, bperiod
        )
        SELECT coalesce(a.out_k1, 'all') AS out_k1, a.out_k2, p.period,
               round(avg(a.val)::numeric, 6) AS avg_val,
               sum(a.pos_c)::int AS pos_c,
               sum(a.neg_c)::int AS neg_c,
               sum(a.neu_c)::int AS neu_c,
               sum(a.items_c)::int AS items_c,
               count(distinct a.id) AS facts_c,
               count(distinct a.ent_id) AS ents_c,
               count(distinct a.id) FILTER (WHERE a.val >= 8.0) AS hi_c,
               count(distinct a.id) FILTER (WHERE a.val < 6.0) AS lo_c
        FROM periods p LEFT JOIN two_arms a ON p.period = a.bperiod
        GROUP BY a.out_k1, a.out_k2, p.period
        ORDER BY 1, 2 NULLS FIRST, 3
    $q$, sid, d1_lo, d1_hi, d2_lo, d2_hi);
    j jsonb;
    two_node jsonb;
    diffs int;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO j;

    WITH RECURSIVE walk(n) AS (
        SELECT j->0->'Plan'
        UNION ALL
        SELECT child FROM walk, jsonb_array_elements(COALESCE(walk.n->'Plans', '[]'::jsonb)) child
    )
    SELECT n INTO two_node
    FROM walk
    WHERE n->>'Custom Plan Provider' = 'Sift Two-Level Aggregate'
    LIMIT 1;

    DROP TABLE IF EXISTS pg_temp.r_sift;
    DROP TABLE IF EXISTS pg_temp.r_pg;
    EXECUTE 'CREATE TEMP TABLE r_sift AS ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'CREATE TEMP TABLE r_pg AS ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT count(*) INTO diffs FROM (
        (SELECT * FROM pg_temp.r_sift EXCEPT ALL SELECT * FROM pg_temp.r_pg)
        UNION ALL
        (SELECT * FROM pg_temp.r_pg EXCEPT ALL SELECT * FROM pg_temp.r_sift)
    ) d;

    INSERT INTO results VALUES (
        label,
        (j->0->'Plan'->>'Total Cost')::numeric,
        (two_node->>'Total Cost')::numeric,
        COALESCE((two_node->>'Stored Preaggregate Arms')::int, 0),
        COALESCE((two_node->>'Streamed Arms')::int, 0),
        diffs
    );
END;
$$;

-- Control: short 2d+2d window without by_day preagg (raw streaming cost)
SELECT pg_temp.run_window('control_short', 1, DATE '2026-11-01', DATE '2026-11-02', DATE '2026-11-03', DATE '2026-11-04');

CREATE INDEX by_day ON facts USING sift_preagg (ent_id, dt, c1, c4)
WITH (
    base = col_idx,
    unnest = 'doc.items',
    dims = 'out_k1, out_k2',
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = tag,
    list_lookup = 'ent_id -> ents(id, kind) | maps(kind, k1=k1, k2=k2) -> (out_k1, out_k2) where COALESCE(c3, ''{}''::integer[]) = ''{}''::integer[] AND out_k1 IS NOT NULL bypass doc.mapped',
    granularity = granule
) WHERE c2 IS NULL;

VACUUM ANALYZE facts;

-- Target: short 2d+2d window with by_day preagg (worth_stored=false -> repriced as TWO_ARM_RAW)
SELECT pg_temp.run_window('target_short', 1, DATE '2026-11-01', DATE '2026-11-02', DATE '2026-11-03', DATE '2026-11-04');

-- Wide window + broad scope: worth_stored=true -> still uses stored preaggregate on all 3 arms
SELECT pg_temp.run_window('target_wide', 2, DATE '2026-01-01', DATE '2026-06-30', DATE '2026-07-01', DATE '2026-12-26');

SELECT
    c.parity_diffs = 0 AS control_parity_ok,
    t.parity_diffs = 0 AS target_short_parity_ok,
    t.stored_arms = 0 AS target_short_no_stored_arms,
    (t.two_cost IS NULL OR t.two_cost >= c.two_cost * 0.8) AS target_short_repriced_as_raw,
    w.parity_diffs = 0 AS target_wide_parity_ok,
    w.stored_arms = 3 AS target_wide_uses_stored_arms
FROM results c
JOIN results t ON t.label = 'target_short'
JOIN results w ON w.label = 'target_wide'
WHERE c.label = 'control_short';

DROP TABLE facts, maps, mem1, ents;
DROP EXTENSION pg_sift;
