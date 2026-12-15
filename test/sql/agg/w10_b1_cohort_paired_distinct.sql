-- Wave 10 Lane w10-b1 (B1-B3, B4, B5):
-- (B1-B3) Uncovered paired + unpaired 3-arm rollups with direct, joined, and derived
--         extra keys defer cleanly together to sift_two_stream (Streamed Arms = 3, 0 preagg traversals).
-- (B4)    Paired arms with nullable key + COUNT(DISTINCT id) share 1 physical scan
--         with payload cache hits and exact PG parity.
-- (B5)    Canonical outer group accumulates certified additive distinct counts directly
--         with mixed covered/uncovered granules and exact PG parity.
CREATE EXTENSION IF NOT EXISTS pg_sift;
CREATE EXTENSION IF NOT EXISTS pg_sift_test;
SET sift.test_limits = 'f2_granule_rows=512';
SET max_parallel_workers_per_gather = 0;

CREATE TEMP TABLE b1_extra_dim (
    id    int4 PRIMARY KEY,
    label text NOT NULL
);
INSERT INTO b1_extra_dim VALUES (1, 'L1'), (2, 'L2'), (3, 'L3'), (4, 'L4'), (5, 'L5');

CREATE TEMP TABLE b1_map (
    id     int4 PRIMARY KEY,
    raw_k1 text NOT NULL,
    raw_k2 text NOT NULL,
    m_k1   text,
    m_k2   text,
    UNIQUE (raw_k1, raw_k2)
);
INSERT INTO b1_map VALUES
    (1, 'a1', 'b1', 'ma1', 'mb1'), (2, 'a1', 'b2', 'ma1', 'mb2'), (3, 'a1', 'b3', 'ma1', 'mb3'),
    (4, 'a2', 'b1', 'ma2', 'mb1'), (5, 'a2', 'b2', 'ma2', 'mb2'), (6, 'a2', 'b3', 'ma2', 'mb3'),
    (7, 'a3', 'b1', 'ma3', 'mb1'), (8, 'a3', 'b2', 'ma3', 'mb2'), (9, 'a3', 'b3', 'ma3', 'mb3'),
    (10, 'a4', 'b1', 'ma4', 'mb1'), (11, 'a4', 'b2', 'ma4', 'mb2'), (12, 'a4', 'b3', 'ma4', 'mb3');

CREATE TEMP TABLE b1_facts (
    id         int4 PRIMARY KEY,
    bucket_id  int4 NOT NULL,
    event_date date NOT NULL,
    col_extra  int4 NOT NULL,
    doc        jsonb NOT NULL,
    items      jsonb NOT NULL CHECK (jsonb_typeof(items) = 'array'),
    deleted_at timestamptz
);

INSERT INTO b1_facts
SELECT g,
       (g % 4) + 1,
       DATE '2025-01-01' + (g % 90),
       (g % 5) + 1,
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('k1', 'a' || ((g % 4) + 1), 'k2', 'b' || ((g % 3) + 1), 'val', ((g % 10) + 1)::float8)
       )),
       jsonb_build_array(
           jsonb_build_object('k1', 'a' || ((g % 4) + 1), 'k2', 'b' || ((g % 3) + 1), 'val', ((g % 10) + 1)::float8)
       ),
       NULL
FROM generate_series(1, 2048) g;

CREATE INDEX b1_map_j ON b1_map USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX b1_extra_dim_j ON b1_extra_dim USING sift_col (id) WITH (track_changes = 'id');

CREATE INDEX b1_facts_col ON b1_facts USING sift_col (id, bucket_id, event_date, col_extra, doc, items, deleted_at)
    WITH (
        key_order = 'bucket_id, event_date',
        paths = 'doc.mapped astext, doc.items[]{k1 astext, k2 astext, val float8}, items[]{k1 astext, k2 astext, val float8}',
        preagg = 'off'
    );

CREATE INDEX b1_facts_preagg ON b1_facts
    USING sift_preagg (bucket_id, date_trunc('month', event_date::timestamp))
    WITH (
        base        = 'b1_facts_col',
        unnest      = 'items',
        dims        = 'k1, k2',
        measures    = 'avg(val), count(val), per_fact',
        granularity = 'granule'
    )
    WHERE deleted_at IS NULL;

CREATE INDEX b1_facts_preagg_k1 ON b1_facts
    USING sift_preagg (bucket_id, date_trunc('month', event_date::timestamp))
    WITH (
        base        = 'b1_facts_col',
        unnest      = 'items',
        dims        = 'k1',
        measures    = 'avg(val), count(val), per_fact',
        granularity = 'granule'
    )
    WHERE deleted_at IS NULL;

VACUUM ANALYZE b1_extra_dim, b1_map, b1_facts;

CREATE OR REPLACE FUNCTION pg_temp.check_parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE d int;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'CREATE TEMP TABLE _s ON COMMIT DROP AS ' || q;
    EXECUTE 'SET LOCAL sift.enable_agg = off';
    EXECUTE 'SET LOCAL enable_seqscan = on';
    EXECUTE 'CREATE TEMP TABLE _p ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO d FROM (
        (SELECT * FROM _s EXCEPT ALL SELECT * FROM _p)
        UNION ALL
        (SELECT * FROM _p EXCEPT ALL SELECT * FROM _s)
    ) x;
    DROP TABLE _s, _p;
    RETURN CASE WHEN d = 0 THEN 'OK' ELSE 'DIFF(' || d || ')' END;
END $$;

CREATE OR REPLACE FUNCTION pg_temp.plan_node(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
    SET LOCAL sift.enable_agg = on;
    SET LOCAL enable_seqscan = off;
    EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, FORMAT JSON) ' || q INTO j;
    RETURN jsonb_path_query_first(j, 'lax $.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")');
END $$;

-- =========================================================================
-- B1-B3: Uncovered 3-arm rollups (unpaired & paired) with direct, joined,
-- and derived extra keys defer together to sift_two_stream (Streamed Arms = 3).
-- =========================================================================

-- B3a: Unpaired 3-arm rollup with direct extra key (col_extra)
SELECT pg_temp.check_parity($$
    WITH periods(period, lo, hi) AS (
        VALUES ('p1', DATE '2025-01-01', DATE '2025-02-15'),
               ('p2', DATE '2025-02-01', DATE '2025-03-31')
    ),
    base AS NOT MATERIALIZED (
        SELECT f.id, f.col_extra, f.doc, p.period, f.event_date AS dt
        FROM b1_facts f JOIN periods p ON f.event_date BETWEEN p.lo AND p.hi
        WHERE f.deleted_at IS NULL
    ),
    mapped AS NOT MATERIALIZED (
        SELECT b.id, b.period, b.dt, b.col_extra, it.val,
               CASE WHEN b.doc ? 'mapped' THEN it.k1 ELSE m.m_k1 END AS c1,
               CASE WHEN b.doc ? 'mapped' THEN it.k2 ELSE m.m_k2 END AS c2
        FROM base b
        CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS it(k1 text, k2 text, val float8)
        LEFT JOIN LATERAL (
            SELECT m_k1, m_k2 FROM b1_map m
            WHERE m.raw_k1 = it.k1 AND m.raw_k2 = it.k2 AND m.m_k1 IS NOT NULL AND NOT (b.doc ? 'mapped')
            LIMIT 1
        ) m ON true
    ),
    arms AS (
        SELECT id, period, dt, col_extra, c1, c2, avg(val) AS v, count(*) AS n
        FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6
        UNION ALL
        SELECT id, period, dt, col_extra, c1, NULL::text AS c2, avg(val) AS v, count(*) AS n
        FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5
        UNION ALL
        SELECT b.id, b.period, b.dt, b.col_extra, NULL::text AS c1, NULL::text AS c2, avg(it.val) AS v, count(*) AS n
        FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS it(k1 text, k2 text, val float8)
        GROUP BY 1, 2, 3, 4
    )
    SELECT period, dt, col_extra, c1, c2, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n, count(*) AS cnt
    FROM arms GROUP BY 1, 2, 3, 4, 5 ORDER BY 1, 2, 3, 4 NULLS FIRST, 5 NULLS FIRST
$$) AS b3_direct_unpaired_parity;

SELECT count(*) > 0 AS reset_ok FROM sift._test_read_stats(true);
SELECT COALESCE((n ->> 'Streamed Arms')::int, 0) = 3 AS b3_direct_stream3,
       COALESCE((n ->> 'Pre-Aggregated Granules')::int, 0) = 0 AS b3_direct_no_preagg
FROM (
    SELECT pg_temp.plan_node($$
        WITH periods(period, lo, hi) AS (
            VALUES ('p1', DATE '2025-01-01', DATE '2025-02-15'),
                   ('p2', DATE '2025-02-01', DATE '2025-03-31')
        ),
        base AS NOT MATERIALIZED (
            SELECT f.id, f.col_extra, f.doc, p.period, f.event_date AS dt
            FROM b1_facts f JOIN periods p ON f.event_date BETWEEN p.lo AND p.hi
            WHERE f.deleted_at IS NULL
        ),
        mapped AS NOT MATERIALIZED (
            SELECT b.id, b.period, b.dt, b.col_extra, it.val,
                   CASE WHEN b.doc ? 'mapped' THEN it.k1 ELSE m.m_k1 END AS c1,
                   CASE WHEN b.doc ? 'mapped' THEN it.k2 ELSE m.m_k2 END AS c2
            FROM base b
            CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS it(k1 text, k2 text, val float8)
            LEFT JOIN LATERAL (
                SELECT m_k1, m_k2 FROM b1_map m
                WHERE m.raw_k1 = it.k1 AND m.raw_k2 = it.k2 AND m.m_k1 IS NOT NULL AND NOT (b.doc ? 'mapped')
                LIMIT 1
            ) m ON true
        ),
        arms AS (
            SELECT id, period, dt, col_extra, c1, c2, avg(val) AS v, count(*) AS n
            FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6
            UNION ALL
            SELECT id, period, dt, col_extra, c1, NULL::text AS c2, avg(val) AS v, count(*) AS n
            FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5
            UNION ALL
            SELECT b.id, b.period, b.dt, b.col_extra, NULL::text AS c1, NULL::text AS c2, avg(it.val) AS v, count(*) AS n
            FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS it(k1 text, k2 text, val float8)
            GROUP BY 1, 2, 3, 4
        )
        SELECT period, dt, col_extra, c1, c2, avg(v), sum(n), count(*) FROM arms GROUP BY 1, 2, 3, 4, 5
    $$) AS n
) q;
SELECT value = 0 AS b3_direct_zero_preagg_traversals
FROM sift._test_read_stats(false) WHERE key = 'preagg_source_traversals';

-- B3b: Paired 3-arm rollup (with COUNT(DISTINCT id)) + derived extra key
SELECT pg_temp.check_parity($$
    WITH periods(period, lo, hi) AS (
        VALUES ('p1', DATE '2025-01-01', DATE '2025-02-15'),
               ('p2', DATE '2025-02-01', DATE '2025-03-31')
    ),
    base AS NOT MATERIALIZED (
        SELECT f.id, CASE WHEN f.col_extra > 2 THEN 'hi' ELSE 'lo' END AS xk, f.doc, p.period, f.event_date AS dt
        FROM b1_facts f JOIN periods p ON f.event_date BETWEEN p.lo AND p.hi
        WHERE f.deleted_at IS NULL
    ),
    mapped AS NOT MATERIALIZED (
        SELECT b.id, b.period, b.dt, b.xk, it.val,
               CASE WHEN b.doc ? 'mapped' THEN it.k1 ELSE m.m_k1 END AS c1,
               CASE WHEN b.doc ? 'mapped' THEN it.k2 ELSE m.m_k2 END AS c2
        FROM base b
        CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS it(k1 text, k2 text, val float8)
        LEFT JOIN LATERAL (
            SELECT m_k1, m_k2 FROM b1_map m
            WHERE m.raw_k1 = it.k1 AND m.raw_k2 = it.k2 AND m.m_k1 IS NOT NULL AND NOT (b.doc ? 'mapped')
            LIMIT 1
        ) m ON true
    ),
    arms AS (
        SELECT id, period, dt, xk, c1, c2, avg(val) AS v, count(*) AS n
        FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6
        UNION ALL
        SELECT id, period, dt, xk, c1, NULL::text AS c2, avg(val) AS v, count(*) AS n
        FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5
        UNION ALL
        SELECT b.id, b.period, b.dt, b.xk, NULL::text AS c1, NULL::text AS c2, avg(it.val) AS v, count(*) AS n
        FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS it(k1 text, k2 text, val float8)
        GROUP BY 1, 2, 3, 4
    )
    SELECT period, dt, xk, c1, c2, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n, count(DISTINCT id) AS facts
    FROM arms GROUP BY 1, 2, 3, 4, 5 ORDER BY 1, 2, 3, 4 NULLS FIRST, 5 NULLS FIRST
$$) AS b3_derived_paired_parity;

SELECT count(*) > 0 AS reset_ok FROM sift._test_read_stats(true);
SELECT COALESCE((n ->> 'Streamed Arms')::int, 0) = 3 AS b3_derived_stream3,
       COALESCE((n ->> 'Pre-Aggregated Granules')::int, 0) = 0 AS b3_derived_no_preagg
FROM (
    SELECT pg_temp.plan_node($$
        WITH periods(period, lo, hi) AS (
            VALUES ('p1', DATE '2025-01-01', DATE '2025-02-15'),
                   ('p2', DATE '2025-02-01', DATE '2025-03-31')
        ),
        base AS NOT MATERIALIZED (
            SELECT f.id, CASE WHEN f.col_extra > 2 THEN 'hi' ELSE 'lo' END AS xk, f.doc, p.period, f.event_date AS dt
            FROM b1_facts f JOIN periods p ON f.event_date BETWEEN p.lo AND p.hi
            WHERE f.deleted_at IS NULL
        ),
        mapped AS NOT MATERIALIZED (
            SELECT b.id, b.period, b.dt, b.xk, it.val,
                   CASE WHEN b.doc ? 'mapped' THEN it.k1 ELSE m.m_k1 END AS c1,
                   CASE WHEN b.doc ? 'mapped' THEN it.k2 ELSE m.m_k2 END AS c2
            FROM base b
            CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS it(k1 text, k2 text, val float8)
            LEFT JOIN LATERAL (
                SELECT m_k1, m_k2 FROM b1_map m
                WHERE m.raw_k1 = it.k1 AND m.raw_k2 = it.k2 AND m.m_k1 IS NOT NULL AND NOT (b.doc ? 'mapped')
                LIMIT 1
            ) m ON true
        ),
        arms AS (
            SELECT id, period, dt, xk, c1, c2, avg(val) AS v, count(*) AS n
            FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6
            UNION ALL
            SELECT id, period, dt, xk, c1, NULL::text AS c2, avg(val) AS v, count(*) AS n
            FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5
            UNION ALL
            SELECT b.id, b.period, b.dt, b.xk, NULL::text AS c1, NULL::text AS c2, avg(it.val) AS v, count(*) AS n
            FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS it(k1 text, k2 text, val float8)
            GROUP BY 1, 2, 3, 4
        )
        SELECT period, dt, xk, c1, c2, avg(v), sum(n), count(DISTINCT id) FROM arms GROUP BY 1, 2, 3, 4, 5
    $$) AS n
) q;
SELECT value = 0 AS b3_derived_zero_preagg_traversals
FROM sift._test_read_stats(false) WHERE key = 'preagg_source_traversals';

-- B3c: Paired 3-arm rollup with joined extra key (d.label via uncovered col_extra)
SELECT pg_temp.check_parity($$
    WITH periods(period, lo, hi) AS (
        VALUES ('p1', DATE '2025-01-01', DATE '2025-02-15'),
               ('p2', DATE '2025-02-01', DATE '2025-03-31')
    ),
    base AS NOT MATERIALIZED (
        SELECT f.id, d.label, f.doc, p.period, f.event_date AS dt
        FROM b1_facts f
        JOIN b1_extra_dim d ON d.id = f.col_extra
        JOIN periods p ON f.event_date BETWEEN p.lo AND p.hi
        WHERE f.deleted_at IS NULL
    ),
    mapped AS NOT MATERIALIZED (
        SELECT b.id, b.period, b.dt, b.label, it.val,
               CASE WHEN b.doc ? 'mapped' THEN it.k1 ELSE m.m_k1 END AS c1,
               CASE WHEN b.doc ? 'mapped' THEN it.k2 ELSE m.m_k2 END AS c2
        FROM base b
        CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS it(k1 text, k2 text, val float8)
        LEFT JOIN LATERAL (
            SELECT m_k1, m_k2 FROM b1_map m
            WHERE m.raw_k1 = it.k1 AND m.raw_k2 = it.k2 AND m.m_k1 IS NOT NULL AND NOT (b.doc ? 'mapped')
            LIMIT 1
        ) m ON true
    ),
    arms AS (
        SELECT id, period, dt, label, c1, c2, avg(val) AS v, count(*) AS n
        FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6
        UNION ALL
        SELECT id, period, dt, label, c1, NULL::text AS c2, avg(val) AS v, count(*) AS n
        FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5
        UNION ALL
        SELECT b.id, b.period, b.dt, b.label, NULL::text AS c1, NULL::text AS c2, avg(it.val) AS v, count(*) AS n
        FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS it(k1 text, k2 text, val float8)
        GROUP BY 1, 2, 3, 4
    )
    SELECT period, dt, label, c1, c2, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n, count(DISTINCT id) AS facts
    FROM arms GROUP BY 1, 2, 3, 4, 5 ORDER BY 1, 2, 3, 4 NULLS FIRST, 5 NULLS FIRST
$$) AS b3_joined_paired_parity;

SELECT COALESCE((n ->> 'Streamed Arms')::int, 0) = 3 AS b3_joined_stream3,
       COALESCE((n ->> 'Pre-Aggregated Granules')::int, 0) = 0 AS b3_joined_no_preagg
FROM (
    SELECT pg_temp.plan_node($$
        WITH periods(period, lo, hi) AS (
            VALUES ('p1', DATE '2025-01-01', DATE '2025-02-15'),
                   ('p2', DATE '2025-02-01', DATE '2025-03-31')
        ),
        base AS NOT MATERIALIZED (
            SELECT f.id, d.label, f.doc, p.period, f.event_date AS dt
            FROM b1_facts f
            JOIN b1_extra_dim d ON d.id = f.col_extra
            JOIN periods p ON f.event_date BETWEEN p.lo AND p.hi
            WHERE f.deleted_at IS NULL
        ),
        mapped AS NOT MATERIALIZED (
            SELECT b.id, b.period, b.dt, b.label, it.val,
                   CASE WHEN b.doc ? 'mapped' THEN it.k1 ELSE m.m_k1 END AS c1,
                   CASE WHEN b.doc ? 'mapped' THEN it.k2 ELSE m.m_k2 END AS c2
            FROM base b
            CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS it(k1 text, k2 text, val float8)
            LEFT JOIN LATERAL (
                SELECT m_k1, m_k2 FROM b1_map m
                WHERE m.raw_k1 = it.k1 AND m.raw_k2 = it.k2 AND m.m_k1 IS NOT NULL AND NOT (b.doc ? 'mapped')
                LIMIT 1
            ) m ON true
        ),
        arms AS (
            SELECT id, period, dt, label, c1, c2, avg(val) AS v, count(*) AS n
            FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6
            UNION ALL
            SELECT id, period, dt, label, c1, NULL::text AS c2, avg(val) AS v, count(*) AS n
            FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5
            UNION ALL
            SELECT b.id, b.period, b.dt, b.label, NULL::text AS c1, NULL::text AS c2, avg(it.val) AS v, count(*) AS n
            FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS it(k1 text, k2 text, val float8)
            GROUP BY 1, 2, 3, 4
        )
        SELECT period, dt, label, c1, c2, avg(v), sum(n), count(DISTINCT id) FROM arms GROUP BY 1, 2, 3, 4, 5
    $$) AS n
) q;

-- =========================================================================
-- B4: 3 arms + nullable key (c2) + COUNT(DISTINCT id) shares 1 traversal
-- with payload cache hits (Arm 0 disjoint + Arm 1/2 paired) and PG parity.
-- =========================================================================
SELECT pg_temp.check_parity($$
    WITH per_fact AS (
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               't0'::text AS tag, it.k1 AS c1, it.k2 AS c2, avg(it.val) AS v, count(it.val) AS n
        FROM b1_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4) AND it.k1 IS NOT NULL
        GROUP BY 1, 2, 4, 5
        UNION ALL
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               't1'::text AS tag, it.k1 AS c1, it.k2 AS c2, avg(it.val) AS v, count(it.val) AS n
        FROM b1_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4) AND it.k1 IS NOT NULL
        GROUP BY 1, 2, 4, 5
        UNION ALL
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               't1'::text AS tag, it.k1 AS c1, NULL::text AS c2, avg(it.val) AS v, count(it.val) AS n
        FROM b1_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4) AND it.k1 IS NOT NULL
        GROUP BY 1, 2, 4
    )
    SELECT dt, tag, c1, c2, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n, count(DISTINCT id) AS facts
    FROM per_fact GROUP BY 1, 2, 3, 4 ORDER BY 1, 2, 3, 4 NULLS FIRST
$$) AS b4_paired_shared_parity;

SELECT count(*) > 0 AS reset_ok FROM sift._test_read_stats(true);
SELECT COALESCE((n ->> 'Pre-Aggregated Granules')::int, 0) = 12 AS b4_preagg_12_grans,
       COALESCE((n ->> 'Stored Preaggregate Arms')::int, 0) = 3 AS b4_stored_arms_3
FROM (
    SELECT pg_temp.plan_node($$
        WITH per_fact AS (
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   't0'::text AS tag, it.k1 AS c1, it.k2 AS c2, avg(it.val) AS v, count(it.val) AS n
            FROM b1_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4) AND it.k1 IS NOT NULL
            GROUP BY 1, 2, 4, 5
            UNION ALL
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   't1'::text AS tag, it.k1 AS c1, it.k2 AS c2, avg(it.val) AS v, count(it.val) AS n
            FROM b1_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4) AND it.k1 IS NOT NULL
            GROUP BY 1, 2, 4, 5
            UNION ALL
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   't1'::text AS tag, it.k1 AS c1, NULL::text AS c2, avg(it.val) AS v, count(it.val) AS n
            FROM b1_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4) AND it.k1 IS NOT NULL
            GROUP BY 1, 2, 4
        )
        SELECT dt, tag, c1, c2, avg(v), sum(n), count(DISTINCT id) FROM per_fact GROUP BY 1, 2, 3, 4
    $$) AS n
) q;
SELECT max(CASE WHEN key = 'preagg_source_traversals' THEN value END) = 1 AS b4_one_traversal,
       max(CASE WHEN key = 'preagg_payload_cache_hits' THEN value END) > 0 AS b4_cache_hits_ok
FROM sift._test_read_stats(false)
WHERE key IN ('preagg_source_traversals', 'preagg_payload_cache_hits');

-- =========================================================================
-- B5: Mixed covered/uncovered granules with paired COUNT(DISTINCT id)
-- stored directly in the canonical outer group.
-- =========================================================================
INSERT INTO b1_facts
SELECT 10000 + g,
       4,
       DATE '2025-01-01' + (g % 90),
       (g % 5) + 1,
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('k1', 'a' || ((g % 4) + 1), 'k2', CASE WHEN g % 3 = 0 THEN NULL ELSE 'b' || ((g % 3) + 1) END, 'val', ((g % 10) + 1)::float8)
       )),
       jsonb_build_array(
           jsonb_build_object('k1', 'a' || ((g % 4) + 1), 'k2', CASE WHEN g % 3 = 0 THEN NULL ELSE 'b' || ((g % 3) + 1) END, 'val', ((g % 10) + 1)::float8)
       ),
       NULL
FROM generate_series(1, 600) g;

VACUUM ANALYZE b1_facts;

SELECT pg_temp.check_parity($$
    WITH per_fact AS (
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               't0'::text AS tag, it.k1 AS c1, it.k2 AS c2, avg(it.val) AS v, count(it.val) AS n
        FROM b1_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4) AND it.k1 IS NOT NULL
        GROUP BY 1, 2, 4, 5
        UNION ALL
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               't1'::text AS tag, it.k1 AS c1, it.k2 AS c2, avg(it.val) AS v, count(it.val) AS n
        FROM b1_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4) AND it.k1 IS NOT NULL
        GROUP BY 1, 2, 4, 5
        UNION ALL
        SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
               't1'::text AS tag, it.k1 AS c1, NULL::text AS c2, avg(it.val) AS v, count(it.val) AS n
        FROM b1_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
        WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4) AND it.k1 IS NOT NULL
        GROUP BY 1, 2, 4
    )
    SELECT dt, tag, c1, c2, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n, count(DISTINCT id) AS facts
    FROM per_fact GROUP BY 1, 2, 3, 4 ORDER BY 1, 2, 3, 4 NULLS FIRST
$$) AS b5_mixed_covered_uncovered_parity;

SELECT COALESCE((n ->> 'Pre-Aggregated Granules')::int, 0) > 0 AS b5_mixed_preagg_ok
FROM (
    SELECT pg_temp.plan_node($$
        WITH per_fact AS (
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   't0'::text AS tag, it.k1 AS c1, it.k2 AS c2, avg(it.val) AS v, count(it.val) AS n
            FROM b1_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4) AND it.k1 IS NOT NULL
            GROUP BY 1, 2, 4, 5
            UNION ALL
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   't1'::text AS tag, it.k1 AS c1, it.k2 AS c2, avg(it.val) AS v, count(it.val) AS n
            FROM b1_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4) AND it.k1 IS NOT NULL
            GROUP BY 1, 2, 4, 5
            UNION ALL
            SELECT f.id, date_trunc('month', f.event_date::timestamp)::date AS dt,
                   't1'::text AS tag, it.k1 AS c1, NULL::text AS c2, avg(it.val) AS v, count(it.val) AS n
            FROM b1_facts f, LATERAL jsonb_to_recordset(f.items) AS it(k1 text, k2 text, val float8)
            WHERE f.deleted_at IS NULL AND f.bucket_id IN (1, 2, 3, 4) AND it.k1 IS NOT NULL
            GROUP BY 1, 2, 4
        )
        SELECT dt, tag, c1, c2, avg(v), sum(n), count(DISTINCT id) FROM per_fact GROUP BY 1, 2, 3, 4
    $$) AS n
) q;

DROP TABLE b1_facts, b1_map, b1_extra_dim;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
