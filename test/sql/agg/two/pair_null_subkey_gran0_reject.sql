-- Regression test for shared cohort preagg granule rejection and single-arm handoff:
--   1. 1_control_clean: 3-arm Two-Level list_lookup rollup with all granules clean (StoredArms=3, Fallback=none)
--   2. 2_gran0_reject: granule-0 verify_null_sub_with_bins rejection leaves only granule 0 uncovered
--      for paired Arms 0 & 1 instead of permanently bailing them (StoredArms=3, StreamedArms=2, Fallback=none)
--   3. 3_later_gran_reject: later-granule paired-arm rejection stays on shared deferred coverage stream
--      instead of disabling deferred_stream for per-arm raw rescans (StoredArms=3, StreamedArms=2, Fallback=none)
--   4. 4_single_arm_no_hybrid: 1-arm Two-Level served by granule preagg avoids spurious cohort fallback
--      (StoredArms=1, StreamedArms=0, Fallback=none)

DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TEMP TABLE ents (
    id int4 PRIMARY KEY,
    kind text NOT NULL
);

CREATE TEMP TABLE mem1 (
    scope_id int4 NOT NULL,
    ent_id int4 NOT NULL,
    c2 timestamptz
);
CREATE UNIQUE INDEX mem1_active_pairs ON mem1 (scope_id, ent_id) WHERE c2 IS NULL;

CREATE TEMP TABLE maps (
    id int4 PRIMARY KEY,
    c3 int4[] NOT NULL DEFAULT '{}',
    kind text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    out_k1 text,
    out_k2 text
);
CREATE INDEX maps_lookup_idx ON maps (kind, k1, k2);

CREATE TEMP TABLE facts (
    id int8 PRIMARY KEY,
    ent_id int4 NOT NULL,
    c1 int4 NOT NULL,
    dt date NOT NULL,
    c4 text NOT NULL,
    c2 timestamptz,
    doc jsonb NOT NULL
);

INSERT INTO ents (id, kind)
SELECT g, 'k' || (g % 2)
FROM generate_series(1, 400) g;

INSERT INTO mem1 (scope_id, ent_id, c2)
SELECT 1, g, NULL
FROM generate_series(1, 400) g
WHERE g % 5 = 0;

INSERT INTO maps (id, c3, kind, k1, k2, out_k1, out_k2) VALUES
    (1, '{}', 'k0', 'c1', 's1', 'g1', 'sub1'),
    (2, '{}', 'k0', 'c1', 's2', 'g1', NULL),
    (3, '{}', 'k0', 'c2', 's1', 'g2', 'sub2'),
    (4, '{}', 'k1', 'c1', 's1', 'g1', 'sub1'),
    (5, '{}', 'k1', 'c1', 's2', 'g1', NULL),
    (6, '{}', 'k1', 'c2', 's1', 'g2', 'sub2');

CREATE INDEX ents_col ON ents USING sift_col (id, kind) WITH (track_changes = id);
CREATE INDEX maps_col ON maps USING sift_col (id, c3, kind, k1, k2, out_k1, out_k2) WITH (track_changes = id);

CREATE TEMP TABLE results (
    stage text PRIMARY KEY,
    parity_ok bool,
    stored_arms int,
    streamed_arms int,
    preagg_grans_ok bool,
    no_fallback bool
);

CREATE PROCEDURE pg_temp.load_clean_and_index() LANGUAGE plpgsql AS $$
BEGIN
    DROP INDEX IF EXISTS scope_a;
    DROP INDEX IF EXISTS by_day;
    DROP INDEX IF EXISTS col_idx;
    TRUNCATE facts;
    INSERT INTO facts (id, ent_id, c1, dt, c4, c2, doc)
    SELECT
        g,
        ((g - 1) % 400) + 1,
        1,
        DATE '2026-11-01' + (((g - 1) / 400) % 10),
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
    FROM generate_series(1, 24000) g;

    CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, c1, dt, c4, c2, doc)
    WITH (
        key_order = 'ent_id, dt',
        paths = 'doc.mapped astext, doc.items[]{k1 astext, k2 astext, tag astext, val float8}',
        preagg = basic
    );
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
    CREATE INDEX scope_a ON facts USING sift_scope (ent_id, dt)
    WITH (
        base = col_idx,
        pairs = 'mem1(ent_id, scope_id) using mem1_active_pairs'
    ) WHERE c2 IS NULL;
    ANALYZE ents, mem1, maps, facts;
END $$;

CREATE PROCEDURE pg_temp.run_check(p_stage text, p_single_arm bool, p_min_grans int) LANGUAGE plpgsql AS $$
DECLARE
    q text := CASE WHEN p_single_arm THEN $q1$
        WITH sel_ents AS MATERIALIZED (
            SELECT e.id, e.kind FROM ents e
            WHERE e.id IN (SELECT m.ent_id FROM mem1 m WHERE m.c2 IS NULL AND m.scope_id = 1)
        ),
        periods AS (
            SELECT * FROM (VALUES ('p1'), ('p2')) AS p(period)
        ),
        f_rows AS NOT MATERIALIZED (
            SELECT f.id, f.ent_id, f.doc, 'p1'::text AS bperiod, e.kind
            FROM facts f JOIN sel_ents e ON e.id = f.ent_id
            WHERE f.c2 IS NULL AND f.dt >= DATE '2026-11-01' AND f.dt <= DATE '2026-11-05'
            UNION ALL
            SELECT f.id, f.ent_id, f.doc, 'p2'::text AS bperiod, e.kind
            FROM facts f JOIN sel_ents e ON e.id = f.ent_id
            WHERE f.c2 IS NULL AND f.dt >= DATE '2026-11-06' AND f.dt <= DATE '2026-11-10'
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
        single_arm AS (
            SELECT id, ent_id, bperiod, avg(val) AS val,
                   count(id) FILTER (WHERE tag = 'pos') AS pos_c,
                   count(id) FILTER (WHERE tag = 'neg') AS neg_c,
                   count(id) FILTER (WHERE tag = 'neu') AS neu_c,
                   count(id) AS items_c
            FROM mapped_items
            GROUP BY id, ent_id, bperiod
        )
        SELECT p.period,
               round(avg(a.val)::numeric, 6) AS avg_val,
               sum(a.pos_c)::int AS pos_c,
               sum(a.neg_c)::int AS neg_c,
               sum(a.neu_c)::int AS neu_c,
               sum(a.items_c)::int AS items_c,
               count(distinct a.id) AS facts_c,
               count(distinct a.ent_id) AS ents_c,
               count(distinct a.id) FILTER (WHERE a.val >= 8.0) AS hi_c,
               count(distinct a.id) FILTER (WHERE a.val < 6.0) AS lo_c
        FROM periods p LEFT JOIN single_arm a ON p.period = a.bperiod
        GROUP BY p.period
        ORDER BY p.period
    $q1$ ELSE $q3$
        WITH sel_ents AS MATERIALIZED (
            SELECT e.id, e.kind FROM ents e
            WHERE e.id IN (SELECT m.ent_id FROM mem1 m WHERE m.c2 IS NULL AND m.scope_id = 1)
        ),
        periods AS (
            SELECT * FROM (VALUES ('p1'), ('p2')) AS p(period)
        ),
        f_rows AS NOT MATERIALIZED (
            SELECT f.id, f.ent_id, f.doc, 'p1'::text AS bperiod, e.kind
            FROM facts f JOIN sel_ents e ON e.id = f.ent_id
            WHERE f.c2 IS NULL AND f.dt >= DATE '2026-11-01' AND f.dt <= DATE '2026-11-05'
            UNION ALL
            SELECT f.id, f.ent_id, f.doc, 'p2'::text AS bperiod, e.kind
            FROM facts f JOIN sel_ents e ON e.id = f.ent_id
            WHERE f.c2 IS NULL AND f.dt >= DATE '2026-11-06' AND f.dt <= DATE '2026-11-10'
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
    $q3$ END;
    j jsonb;
    two_node jsonb;
    diff_cnt int;
BEGIN
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'CREATE TEMP TABLE res_on AS ' || q;
    SET LOCAL sift.enable_agg = off;
    EXECUTE 'CREATE TEMP TABLE res_off AS ' || q;
    SET LOCAL sift.enable_agg = on;

    SELECT count(*) INTO diff_cnt FROM (
        (TABLE res_on EXCEPT ALL TABLE res_off)
        UNION ALL
        (TABLE res_off EXCEPT ALL TABLE res_on)
    ) d;

    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) ' || q INTO j;
    SELECT n INTO two_node
    FROM jsonb_path_query(j, '$.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")') n
    LIMIT 1;

    INSERT INTO results VALUES (
        p_stage,
        diff_cnt = 0,
        coalesce((two_node->>'Stored Preaggregate Arms')::int, 0),
        coalesce((two_node->>'Streamed Arms')::int, 0),
        coalesce((two_node->>'Pre-Aggregated Granules')::int, 0) >= p_min_grans,
        (two_node->>'Fallback Reason') IS NULL
    );
    DROP TABLE res_on, res_off;
END $$;

-- 1. Clean control + 4. Single-arm without hybrid
CALL pg_temp.load_clean_and_index();
CALL pg_temp.run_check('1_control_clean', false, 27);
CALL pg_temp.run_check('4_single_arm_no_hybrid', true, 9);

-- 2. Granule-0 mixed-bucket k2 IS NULL rejection
UPDATE facts
SET doc = jsonb_build_object(
    'items', jsonb_build_array(
        jsonb_build_object('k1', 'c1', 'k2', 's2', 'tag', 'pos', 'val', 4.5),
        jsonb_build_object('k1', 'c1', 'k2', 's1', 'tag', 'pos', 'val', 9.0)
    )
)
WHERE id = (SELECT min(id) FROM facts WHERE ent_id = 5 AND dt = DATE '2026-11-01');

-- Exceed MAX_AMBIG_ROWS (64) so ambiguous null-subkey resolution falls back to granule-0 rejection.
INSERT INTO facts (id, ent_id, c1, dt, c4, c2, doc)
SELECT
    g, 5, 1, DATE '2026-11-01', 'p1', NULL,
    jsonb_build_object(
        'items', jsonb_build_array(
            jsonb_build_object('k1', 'c1', 'k2', 's2', 'tag', 'neg', 'val', 3.0)
        )
    )
FROM generate_series(999900, 999964) g;
REINDEX INDEX col_idx;
REINDEX INDEX by_day;
REINDEX INDEX scope_a;
ANALYZE facts;
CALL pg_temp.run_check('2_gran0_reject', false, 25);

-- 3. Later-granule (granule 8) mixed-bucket k2 IS NULL rejection
CALL pg_temp.load_clean_and_index();
UPDATE facts
SET doc = jsonb_build_object(
    'items', jsonb_build_array(
        jsonb_build_object('k1', 'c1', 'k2', 's2', 'tag', 'pos', 'val', 4.5),
        jsonb_build_object('k1', 'c1', 'k2', 's1', 'tag', 'pos', 'val', 9.0)
    )
)
WHERE id = (SELECT max(id) FROM facts WHERE ent_id = 395 AND dt = DATE '2026-11-10');

-- Exceed MAX_AMBIG_ROWS (64) so ambiguous null-subkey resolution falls back to later-granule rejection.
INSERT INTO facts (id, ent_id, c1, dt, c4, c2, doc)
SELECT
    g, 395, 1, DATE '2026-11-10', 'p1', NULL,
    jsonb_build_object(
        'items', jsonb_build_array(
            jsonb_build_object('k1', 'c1', 'k2', 's2', 'tag', 'neg', 'val', 3.0)
        )
    )
FROM generate_series(999900, 999964) g;
REINDEX INDEX col_idx;
REINDEX INDEX by_day;
REINDEX INDEX scope_a;
ANALYZE facts;
CALL pg_temp.run_check('3_later_gran_reject', false, 25);

SELECT stage, parity_ok, stored_arms, streamed_arms, preagg_grans_ok, no_fallback
FROM results
ORDER BY stage;

DROP PROCEDURE pg_temp.run_check(text, bool, int);
DROP PROCEDURE pg_temp.load_clean_and_index();
DROP TABLE results, facts, maps, mem1, ents;
