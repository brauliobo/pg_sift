-- Regression coverage for two P0 performance fixes:
-- (1) granularity='part' list_lookup derived sift_preagg must bind on multi-granule
--     per-granule scans (e.g. date-range filter) instead of being skipped.
-- (2) 3-arm UNION ALL two-level aggregate with an extra grouping dimension not covered
--     by sift_preagg must bail cleanly and stream all 3 arms (Streamed Arms = 3).
CREATE EXTENSION IF NOT EXISTS pg_sift;
CREATE EXTENSION IF NOT EXISTS pg_sift_test;
SET sift.test_limits = 'f2_granule_rows=512';
SET max_parallel_workers_per_gather = 0;

CREATE TEMP TABLE p0_dim (
    id     int4 PRIMARY KEY,
    kind   text NOT NULL,
    region text NOT NULL
);
INSERT INTO p0_dim VALUES (1, 'k1', 'r1'), (2, 'k1', 'r2'), (3, 'k2', 'r3'), (4, 'k2', 'r4');

CREATE TEMP TABLE p0_map (
    id         int4 PRIMARY KEY,
    kind       text NOT NULL,
    raw_c1     text NOT NULL,
    raw_c2     text NOT NULL,
    mapped_c1  text,
    mapped_c2  text,
    UNIQUE (kind, raw_c1, raw_c2)
);
INSERT INTO p0_map VALUES
    (1, 'k1', 'c1', 's1', 'mc1', 'ms1'),
    (2, 'k1', 'c2', 's2', 'mc2', 'ms2'),
    (3, 'k2', 'c1', 's1', 'mc1', 'ms1'),
    (4, 'k2', 'c2', 's2', 'mc2', 'ms2');

CREATE TEMP TABLE p0_facts (
    id         int4 PRIMARY KEY,
    dim_id     int4 NOT NULL,
    event_date date NOT NULL,
    col_extra  int4 NOT NULL,
    doc        jsonb NOT NULL,
    deleted_at timestamptz
);
INSERT INTO p0_facts
SELECT g,
       (g % 4) + 1,
       DATE '2025-01-01' + (g % 90),
       (g % 5) + 1,
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('c1', 'c' || ((g % 2) + 1), 'c2', 's' || ((g % 2) + 1), 'val', ((g % 10) + 1)::float8)
       )),
       NULL
FROM generate_series(1, 2048) g;

CREATE INDEX p0_dim_j ON p0_dim USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX p0_map_j ON p0_map USING sift_col (id) WITH (track_changes = 'id');

CREATE INDEX p0_facts_col ON p0_facts USING sift_col (id, dim_id, event_date, col_extra, doc, deleted_at)
    WITH (
        key_order = 'event_date, dim_id',
        paths = 'doc.mapped astext, doc.items[]{c1 astext, c2 astext, val float8}',
        preagg = 'off'
    );

CREATE INDEX p0_facts_preagg ON p0_facts
    USING sift_preagg (dim_id, date_trunc('month', event_date::timestamp))
    WITH (
        base        = 'p0_facts_col',
        unnest      = 'doc.items',
        dims        = 'mapped_c1, mapped_c2',
        measures    = 'avg(val), count(val), per_fact',
        granularity = 'part',
        list_lookup = 'dim_id -> p0_dim(id, kind) | p0_map(kind, raw_c1=c1, raw_c2=c2) -> (mapped_c1, mapped_c2) where mapped_c1 IS NOT NULL bypass doc.mapped'
    )
    WHERE deleted_at IS NULL;

VACUUM ANALYZE p0_dim, p0_map, p0_facts;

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

-- P0 #1: granularity='part' list_lookup derived preagg on non-whole-part date-range scan
SELECT pg_temp.check_parity($$
    WITH base AS NOT MATERIALIZED (
        SELECT f.id, f.dim_id, d.kind, f.doc, date_trunc('month', f.event_date::timestamp)::date AS dt
        FROM p0_facts f JOIN p0_dim d ON d.id = f.dim_id
        WHERE f.deleted_at IS NULL AND f.dim_id IN (1, 2, 3, 4)
          AND f.event_date >= DATE '2025-01-15' AND f.event_date <= DATE '2025-03-15'
    ),
    mapped AS NOT MATERIALIZED (
        SELECT b.id, b.dt, i.val,
               CASE WHEN b.doc ? 'mapped' THEN i.c1 ELSE m.mapped_c1 END AS c1,
               CASE WHEN b.doc ? 'mapped' THEN i.c2 ELSE m.mapped_c2 END AS c2
        FROM base b
        CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') i(c1 text, c2 text, val float8)
        LEFT JOIN LATERAL (
            SELECT mapped_c1, mapped_c2 FROM p0_map m
            WHERE m.kind = b.kind AND m.raw_c1 = i.c1 AND m.raw_c2 = i.c2
              AND m.mapped_c1 IS NOT NULL AND NOT (b.doc ? 'mapped')
            LIMIT 1
        ) m ON true
    ),
    per_fact AS (
        SELECT id, dt, c1, c2, avg(val) AS v, count(val) AS n
        FROM mapped WHERE c1 IS NOT NULL
        GROUP BY 1, 2, 3, 4
    )
    SELECT dt, c1, c2, round(avg(v)::numeric, 4) AS avg_v, sum(n) AS total_n, count(*) AS cnt
    FROM per_fact GROUP BY 1, 2, 3 ORDER BY 1, 2, 3
$$) AS p0_part_preagg_parity;

SELECT COALESCE((n ->> 'Pre-Aggregated Granules')::int, 0) > 0 AS p0_part_preagg_grans_ok,
       COALESCE((n ->> 'Stored Preaggregate Arms')::int, 0) > 0 AS p0_part_preagg_arms_ok
FROM (
    SELECT pg_temp.plan_node($$
        WITH base AS NOT MATERIALIZED (
            SELECT f.id, f.dim_id, d.kind, f.doc, date_trunc('month', f.event_date::timestamp)::date AS dt
            FROM p0_facts f JOIN p0_dim d ON d.id = f.dim_id
            WHERE f.deleted_at IS NULL AND f.dim_id IN (1, 2, 3, 4)
              AND f.event_date >= DATE '2025-01-15' AND f.event_date <= DATE '2025-03-15'
        ),
        mapped AS NOT MATERIALIZED (
            SELECT b.id, b.dt, i.val,
                   CASE WHEN b.doc ? 'mapped' THEN i.c1 ELSE m.mapped_c1 END AS c1,
                   CASE WHEN b.doc ? 'mapped' THEN i.c2 ELSE m.mapped_c2 END AS c2
            FROM base b
            CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') i(c1 text, c2 text, val float8)
            LEFT JOIN LATERAL (
                SELECT mapped_c1, mapped_c2 FROM p0_map m
                WHERE m.kind = b.kind AND m.raw_c1 = i.c1 AND m.raw_c2 = i.c2
                  AND m.mapped_c1 IS NOT NULL AND NOT (b.doc ? 'mapped')
                LIMIT 1
            ) m ON true
        ),
        per_fact AS (
            SELECT id, dt, c1, c2, avg(val) AS v, count(val) AS n
            FROM mapped WHERE c1 IS NOT NULL
            GROUP BY 1, 2, 3, 4
        )
        SELECT dt, c1, c2, avg(v), sum(n), count(*) FROM per_fact GROUP BY 1, 2, 3
    $$) AS n
) q;

-- P0 #2: 3-arm UNION ALL two-level aggregate with uncovered col_extra streams all 3 arms
SELECT pg_temp.check_parity($$
    WITH periods(period, lo, hi) AS (
        VALUES ('p1', DATE '2025-01-01', DATE '2025-02-15'),
               ('p2', DATE '2025-02-01', DATE '2025-03-31')
    ),
    base AS NOT MATERIALIZED (
        SELECT f.id, f.dim_id, d.kind, f.col_extra, f.doc, p.period, f.event_date AS bucket
        FROM p0_facts f
        JOIN p0_dim d ON d.id = f.dim_id
        JOIN periods p ON f.event_date BETWEEN p.lo AND p.hi
        WHERE f.deleted_at IS NULL
    ),
    mapped AS NOT MATERIALIZED (
        SELECT b.id, b.dim_id, b.period, b.bucket, b.col_extra, i.val,
               CASE WHEN b.doc ? 'mapped' THEN i.c1 ELSE m.mapped_c1 END AS c1,
               CASE WHEN b.doc ? 'mapped' THEN i.c2 ELSE m.mapped_c2 END AS c2
        FROM base b
        CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(c1 text, c2 text, val float8)
        LEFT JOIN LATERAL (
            SELECT mapped_c1, mapped_c2 FROM p0_map m
            WHERE m.kind = b.kind AND m.raw_c1 = i.c1 AND m.raw_c2 = i.c2
              AND m.mapped_c1 IS NOT NULL AND NOT (b.doc ? 'mapped')
            LIMIT 1
        ) m ON true
    ),
    arms AS (
        SELECT id, dim_id, period, bucket, col_extra, c1, c2, avg(val) AS val, count(*) AS n
        FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6, 7
        UNION ALL
        SELECT id, dim_id, period, bucket, col_extra, c1, NULL::text AS c2, avg(val) AS val, count(*) AS n
        FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6
        UNION ALL
        SELECT b.id, b.dim_id, b.period, b.bucket, b.col_extra, NULL::text AS c1, NULL::text AS c2, avg(i.val) AS val, count(*) AS n
        FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(c1 text, c2 text, val float8)
        GROUP BY 1, 2, 3, 4, 5
    )
    SELECT period, bucket, col_extra, c1, c2, round(avg(val)::numeric, 4) AS avg_val, sum(n) AS total_n,
           count(DISTINCT id) AS facts, count(DISTINCT dim_id) AS dims
    FROM arms GROUP BY 1, 2, 3, 4, 5
    ORDER BY 1, 2, 3, 4 NULLS FIRST, 5 NULLS FIRST
$$) AS p0_stream3_parity;

SELECT COALESCE((n ->> 'Streamed Arms')::int, 0) = 3 AS p0_stream3_arms_ok,
       COALESCE((n ->> 'Pre-Aggregated Granules')::int, 0) = 0 AS p0_stream3_no_preagg
FROM (
    SELECT pg_temp.plan_node($$
        WITH periods(period, lo, hi) AS (
            VALUES ('p1', DATE '2025-01-01', DATE '2025-02-15'),
                   ('p2', DATE '2025-02-01', DATE '2025-03-31')
        ),
        base AS NOT MATERIALIZED (
            SELECT f.id, f.dim_id, d.kind, f.col_extra, f.doc, p.period, f.event_date AS bucket
            FROM p0_facts f
            JOIN p0_dim d ON d.id = f.dim_id
            JOIN periods p ON f.event_date BETWEEN p.lo AND p.hi
            WHERE f.deleted_at IS NULL
        ),
        mapped AS NOT MATERIALIZED (
            SELECT b.id, b.dim_id, b.period, b.bucket, b.col_extra, i.val,
                   CASE WHEN b.doc ? 'mapped' THEN i.c1 ELSE m.mapped_c1 END AS c1,
                   CASE WHEN b.doc ? 'mapped' THEN i.c2 ELSE m.mapped_c2 END AS c2
            FROM base b
            CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(c1 text, c2 text, val float8)
            LEFT JOIN LATERAL (
                SELECT mapped_c1, mapped_c2 FROM p0_map m
                WHERE m.kind = b.kind AND m.raw_c1 = i.c1 AND m.raw_c2 = i.c2
                  AND m.mapped_c1 IS NOT NULL AND NOT (b.doc ? 'mapped')
                LIMIT 1
            ) m ON true
        ),
        arms AS (
            SELECT id, dim_id, period, bucket, col_extra, c1, c2, avg(val) AS val, count(*) AS n
            FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6, 7
            UNION ALL
            SELECT id, dim_id, period, bucket, col_extra, c1, NULL::text AS c2, avg(val) AS val, count(*) AS n
            FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6
            UNION ALL
            SELECT b.id, b.dim_id, b.period, b.bucket, b.col_extra, NULL::text AS c1, NULL::text AS c2, avg(i.val) AS val, count(*) AS n
            FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(c1 text, c2 text, val float8)
            GROUP BY 1, 2, 3, 4, 5
        )
        SELECT period, bucket, col_extra, c1, c2, avg(val) AS avg_val, sum(n) AS total_n,
               count(DISTINCT id) AS facts, count(DISTINCT dim_id) AS dims
        FROM arms GROUP BY 1, 2, 3, 4, 5
    $$) AS n
) q;

DROP TABLE p0_facts, p0_map, p0_dim;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
