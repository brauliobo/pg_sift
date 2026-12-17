-- Regression coverage for two Wave 10 benchmark regressions:
-- (1) 3-arm UNION ALL two-level aggregate over jsonb_to_recordset + lookup mapping
--     with correlated EXISTS (... WHERE e.tag = 'neg') reusing stream 0 must keep
--     Custom Scan (Sift Two-Level Aggregate) and not decline [cost].
-- (2) 3-arm UNION ALL two-level aggregate with selective scalar equality
--     WHERE attr_id = 1 (uncovered by derived sift_preagg) must bail during
--     shared cohort probe and defer all 3 arms to sift_two_stream (Streamed Arms = 3,
--     0 preagg source traversals).
CREATE EXTENSION IF NOT EXISTS pg_sift;
CREATE EXTENSION IF NOT EXISTS pg_sift_test;
SET sift.test_limits = 'f2_granule_rows=512';
SET max_parallel_workers_per_gather = 0;

CREATE TEMP TABLE w10_r_dim (
    id   int4 PRIMARY KEY,
    kind text NOT NULL
);
INSERT INTO w10_r_dim VALUES (1, 'k1'), (2, 'k1'), (3, 'k2'), (4, 'k2');

CREATE TEMP TABLE w10_r_map (
    id        int4 PRIMARY KEY,
    kind      text NOT NULL,
    raw_c1    text NOT NULL,
    raw_c2    text NOT NULL,
    mapped_c1 text,
    mapped_c2 text,
    UNIQUE (kind, raw_c1, raw_c2)
);
INSERT INTO w10_r_map VALUES
    (1, 'k1', 'c1', 's1', 'mc1', 'ms1'),
    (2, 'k1', 'c2', 's2', 'mc2', 'ms2'),
    (3, 'k2', 'c1', 's1', 'mc1', 'ms1'),
    (4, 'k2', 'c2', 's2', 'mc2', 'ms2');

CREATE TEMP TABLE w10_r_facts (
    id         int4 PRIMARY KEY,
    dim_id     int4 NOT NULL,
    event_date date NOT NULL,
    attr_id    int4 NOT NULL,
    doc        jsonb NOT NULL,
    deleted_at timestamptz
);
INSERT INTO w10_r_facts
SELECT g,
       (g % 4) + 1,
       DATE '2025-01-01' + (g % 90),
       (g % 5) + 1,
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object(
               'c1', 'c' || ((g % 2) + 1),
               'c2', 's' || ((g % 2) + 1),
               'val', ((g % 10) + 1)::float8,
               'tag', CASE WHEN g % 3 = 0 THEN 'neg' ELSE 'pos' END
           )
       )),
       NULL
FROM generate_series(1, 4096) g;

CREATE INDEX w10_r_dim_j ON w10_r_dim USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX w10_r_map_j ON w10_r_map USING sift_col (id) WITH (track_changes = 'id');

CREATE INDEX w10_r_facts_col ON w10_r_facts USING sift_col (id, dim_id, event_date, attr_id, doc, deleted_at)
    WITH (
        key_order = 'event_date, dim_id',
        paths = 'doc.mapped astext, doc.items[]{c1 astext, c2 astext, val float8, tag astext}',
        preagg = 'off'
    );

CREATE INDEX w10_r_facts_preagg ON w10_r_facts
    USING sift_preagg (dim_id, date_trunc('month', event_date::timestamp))
    WITH (
        base        = 'w10_r_facts_col',
        unnest      = 'doc.items',
        dims        = 'mapped_c1, mapped_c2',
        measures    = 'avg(val), count(val), per_fact',
        granularity = 'part',
        list_lookup = 'dim_id -> w10_r_dim(id, kind) | w10_r_map(kind, raw_c1=c1, raw_c2=c2) -> (mapped_c1, mapped_c2) where mapped_c1 IS NOT NULL bypass doc.mapped'
    )
    WHERE deleted_at IS NULL;

VACUUM ANALYZE w10_r_dim, w10_r_map, w10_r_facts;

CREATE OR REPLACE FUNCTION pg_temp.check_parity(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE d int;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'CREATE TEMP TABLE _s ON COMMIT DROP AS ' || q;
    EXECUTE 'SET LOCAL sift.enable_agg = off';
    EXECUTE 'CREATE TEMP TABLE _p ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO d FROM (
        (SELECT * FROM _s EXCEPT ALL SELECT * FROM _p)
        UNION ALL
        (SELECT * FROM _p EXCEPT ALL SELECT * FROM _s)
    ) x;
    DROP TABLE _s, _p;
    RETURN CASE WHEN d = 0 THEN 'OK' ELSE 'DIFF(' || d || ')' END;
END $$;

CREATE OR REPLACE FUNCTION pg_temp.plan_json(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
    SET LOCAL sift.enable_agg = on;
    EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, FORMAT JSON) ' || q INTO j;
    RETURN j;
END $$;

-- Regression #1: Correlated element-enum/text EXISTS reusing stream 0 keeps
-- Sift Two-Level Aggregate (no 3x Sift Aggregate + Sift Sort fallback).
SELECT pg_temp.check_parity($$
    WITH periods(period, lo, hi) AS (
        VALUES ('p1', DATE '2025-01-01', DATE '2025-02-15'),
               ('p2', DATE '2025-02-01', DATE '2025-03-31')
    ),
    base AS NOT MATERIALIZED (
        SELECT f.id, f.dim_id, d.kind, f.doc, p.period,
               date_trunc('month', f.event_date::timestamp)::date AS bucket
        FROM w10_r_facts f
        JOIN w10_r_dim d ON d.id = f.dim_id
        JOIN periods p ON f.event_date BETWEEN p.lo AND p.hi
        WHERE f.deleted_at IS NULL
          AND EXISTS (
              SELECT 1 FROM jsonb_to_recordset(f.doc -> 'items') e(tag text)
              WHERE e.tag = 'neg'
          )
    ),
    mapped AS NOT MATERIALIZED (
        SELECT b.id, b.dim_id, b.period, b.bucket, i.val,
               CASE WHEN b.doc ? 'mapped' THEN i.c1 ELSE m.mapped_c1 END AS c1,
               CASE WHEN b.doc ? 'mapped' THEN i.c2 ELSE m.mapped_c2 END AS c2
        FROM base b
        CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(c1 text, c2 text, val float8, tag text)
        LEFT JOIN LATERAL (
            SELECT mapped_c1, mapped_c2 FROM w10_r_map m
            WHERE m.kind = b.kind AND m.raw_c1 = i.c1 AND m.raw_c2 = i.c2
              AND m.mapped_c1 IS NOT NULL AND NOT (b.doc ? 'mapped')
            LIMIT 1
        ) m ON true
    ),
    arms AS (
        SELECT id, dim_id, period, bucket, c1, c2, avg(val) AS val, count(*) AS n
        FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6
        UNION ALL
        SELECT id, dim_id, period, bucket, c1, NULL::text AS c2, avg(val) AS val, count(*) AS n
        FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5
        UNION ALL
        SELECT b.id, b.dim_id, b.period, b.bucket, NULL::text AS c1, NULL::text AS c2, avg(i.val) AS val, count(*) AS n
        FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(c1 text, c2 text, val float8, tag text)
        GROUP BY 1, 2, 3, 4
    )
    SELECT period, bucket, c1, c2, round(avg(val)::numeric, 4) AS avg_val, sum(n) AS total_n,
           count(DISTINCT id) AS facts, count(DISTINCT dim_id) AS dims
    FROM arms GROUP BY 1, 2, 3, 4
    ORDER BY 1, 2, 3 NULLS FIRST, 4 NULLS FIRST
$$) AS reg1_exists_parity;

SELECT jsonb_path_exists(j, 'lax $.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")') AS reg1_has_two_level,
       NOT jsonb_path_exists(j, 'lax $.** ? (@."Custom Plan Provider" == "Sift Sort")') AS reg1_no_sift_sort
FROM (
    SELECT pg_temp.plan_json($$
        WITH periods(period, lo, hi) AS (
            VALUES ('p1', DATE '2025-01-01', DATE '2025-02-15'),
                   ('p2', DATE '2025-02-01', DATE '2025-03-31')
        ),
        base AS NOT MATERIALIZED (
            SELECT f.id, f.dim_id, d.kind, f.doc, p.period,
                   date_trunc('month', f.event_date::timestamp)::date AS bucket
            FROM w10_r_facts f
            JOIN w10_r_dim d ON d.id = f.dim_id
            JOIN periods p ON f.event_date BETWEEN p.lo AND p.hi
            WHERE f.deleted_at IS NULL
              AND EXISTS (
                  SELECT 1 FROM jsonb_to_recordset(f.doc -> 'items') e(tag text)
                  WHERE e.tag = 'neg'
              )
        ),
        mapped AS NOT MATERIALIZED (
            SELECT b.id, b.dim_id, b.period, b.bucket, i.val,
                   CASE WHEN b.doc ? 'mapped' THEN i.c1 ELSE m.mapped_c1 END AS c1,
                   CASE WHEN b.doc ? 'mapped' THEN i.c2 ELSE m.mapped_c2 END AS c2
            FROM base b
            CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(c1 text, c2 text, val float8, tag text)
            LEFT JOIN LATERAL (
                SELECT mapped_c1, mapped_c2 FROM w10_r_map m
                WHERE m.kind = b.kind AND m.raw_c1 = i.c1 AND m.raw_c2 = i.c2
                  AND m.mapped_c1 IS NOT NULL AND NOT (b.doc ? 'mapped')
                LIMIT 1
            ) m ON true
        ),
        arms AS (
            SELECT id, dim_id, period, bucket, c1, c2, avg(val) AS val, count(*) AS n
            FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6
            UNION ALL
            SELECT id, dim_id, period, bucket, c1, NULL::text AS c2, avg(val) AS val, count(*) AS n
            FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5
            UNION ALL
            SELECT b.id, b.dim_id, b.period, b.bucket, NULL::text AS c1, NULL::text AS c2, avg(i.val) AS val, count(*) AS n
            FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(c1 text, c2 text, val float8, tag text)
            GROUP BY 1, 2, 3, 4
        )
        SELECT period, bucket, c1, c2, avg(val) AS avg_val, sum(n) AS total_n,
               count(DISTINCT id) AS facts, count(DISTINCT dim_id) AS dims
        FROM arms GROUP BY 1, 2, 3, 4
        ORDER BY 1, 2, 3 NULLS FIRST, 4 NULLS FIRST
    $$) AS j
) q;

SELECT arm, used, slug FROM sift.explain_why($$
    WITH periods(period, lo, hi) AS (
        VALUES ('p1', DATE '2025-01-01', DATE '2025-02-15'),
               ('p2', DATE '2025-02-01', DATE '2025-03-31')
    ),
    base AS NOT MATERIALIZED (
        SELECT f.id, f.dim_id, d.kind, f.doc, p.period,
               date_trunc('month', f.event_date::timestamp)::date AS bucket
        FROM w10_r_facts f
        JOIN w10_r_dim d ON d.id = f.dim_id
        JOIN periods p ON f.event_date BETWEEN p.lo AND p.hi
        WHERE f.deleted_at IS NULL
          AND EXISTS (
              SELECT 1 FROM jsonb_to_recordset(f.doc -> 'items') e(tag text)
              WHERE e.tag = 'neg'
          )
    ),
    mapped AS NOT MATERIALIZED (
        SELECT b.id, b.dim_id, b.period, b.bucket, i.val,
               CASE WHEN b.doc ? 'mapped' THEN i.c1 ELSE m.mapped_c1 END AS c1,
               CASE WHEN b.doc ? 'mapped' THEN i.c2 ELSE m.mapped_c2 END AS c2
        FROM base b
        CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(c1 text, c2 text, val float8, tag text)
        LEFT JOIN LATERAL (
            SELECT mapped_c1, mapped_c2 FROM w10_r_map m
            WHERE m.kind = b.kind AND m.raw_c1 = i.c1 AND m.raw_c2 = i.c2
              AND m.mapped_c1 IS NOT NULL AND NOT (b.doc ? 'mapped')
            LIMIT 1
        ) m ON true
    ),
    arms AS (
        SELECT id, dim_id, period, bucket, c1, c2, avg(val) AS val, count(*) AS n
        FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6
        UNION ALL
        SELECT id, dim_id, period, bucket, c1, NULL::text AS c2, avg(val) AS val, count(*) AS n
        FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5
        UNION ALL
        SELECT b.id, b.dim_id, b.period, b.bucket, NULL::text AS c1, NULL::text AS c2, avg(i.val) AS val, count(*) AS n
        FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(c1 text, c2 text, val float8, tag text)
        GROUP BY 1, 2, 3, 4
    )
    SELECT period, bucket, c1, c2, avg(val) AS avg_val, sum(n) AS total_n,
           count(DISTINCT id) AS facts, count(DISTINCT dim_id) AS dims
    FROM arms GROUP BY 1, 2, 3, 4
    ORDER BY 1, 2, 3 NULLS FIRST, 4 NULLS FIRST
$$) WHERE arm = 'two_level';

-- Regression #2: Selective scalar equality WHERE attr_id = 1 (not in sift_preagg)
-- defers all 3 arms together to sift_two_stream (Streamed Arms = 3, 0 preagg
-- traversals, 1 raw traversal).
SELECT pg_temp.check_parity($$
    WITH periods(period, lo, hi) AS (
        VALUES ('p1', DATE '2025-01-01', DATE '2025-02-15'),
               ('p2', DATE '2025-02-01', DATE '2025-03-31')
    ),
    base AS NOT MATERIALIZED (
        SELECT f.id, f.dim_id, d.kind, f.doc, p.period,
               date_trunc('month', f.event_date::timestamp)::date AS bucket
        FROM w10_r_facts f
        JOIN w10_r_dim d ON d.id = f.dim_id
        JOIN periods p ON f.event_date BETWEEN p.lo AND p.hi
        WHERE f.deleted_at IS NULL
          AND f.event_date >= DATE '2025-01-15'
          AND f.attr_id = 1
    ),
    mapped AS NOT MATERIALIZED (
        SELECT b.id, b.dim_id, b.period, b.bucket, i.val,
               CASE WHEN b.doc ? 'mapped' THEN i.c1 ELSE m.mapped_c1 END AS c1,
               CASE WHEN b.doc ? 'mapped' THEN i.c2 ELSE m.mapped_c2 END AS c2
        FROM base b
        CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(c1 text, c2 text, val float8)
        LEFT JOIN LATERAL (
            SELECT mapped_c1, mapped_c2 FROM w10_r_map m
            WHERE m.kind = b.kind AND m.raw_c1 = i.c1 AND m.raw_c2 = i.c2
              AND m.mapped_c1 IS NOT NULL AND NOT (b.doc ? 'mapped')
            LIMIT 1
        ) m ON true
    ),
    arms AS (
        SELECT id, dim_id, period, bucket, c1, c2, avg(val) AS val, count(*) AS n
        FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6
        UNION ALL
        SELECT id, dim_id, period, bucket, c1, NULL::text AS c2, avg(val) AS val, count(*) AS n
        FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5
        UNION ALL
        SELECT b.id, b.dim_id, b.period, b.bucket, NULL::text AS c1, NULL::text AS c2, avg(i.val) AS val, count(*) AS n
        FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(c1 text, c2 text, val float8)
        GROUP BY 1, 2, 3, 4
    )
    SELECT period, bucket, c1, c2, round(avg(val)::numeric, 4) AS avg_val, sum(n) AS total_n,
           count(DISTINCT id) AS facts, count(DISTINCT dim_id) AS dims
    FROM arms GROUP BY 1, 2, 3, 4
    ORDER BY 1, 2, 3 NULLS FIRST, 4 NULLS FIRST
$$) AS reg2_attr_parity;

SELECT count(*) >= 0 AS stats_reset FROM sift._test_read_stats(true);

SELECT COALESCE((n ->> 'Streamed Arms')::int, 0) = 3 AS reg2_streamed_3,
       COALESCE((n ->> 'Pre-Aggregated Granules')::int, 0) = 0 AS reg2_no_preagg
FROM (
    SELECT jsonb_path_query_first(
        pg_temp.plan_json($$
            WITH periods(period, lo, hi) AS (
                VALUES ('p1', DATE '2025-01-01', DATE '2025-02-15'),
                       ('p2', DATE '2025-02-01', DATE '2025-03-31')
            ),
            base AS NOT MATERIALIZED (
                SELECT f.id, f.dim_id, d.kind, f.doc, p.period,
                       date_trunc('month', f.event_date::timestamp)::date AS bucket
                FROM w10_r_facts f
                JOIN w10_r_dim d ON d.id = f.dim_id
                JOIN periods p ON f.event_date BETWEEN p.lo AND p.hi
                WHERE f.deleted_at IS NULL
                  AND f.event_date >= DATE '2025-01-15'
                  AND f.attr_id = 1
            ),
            mapped AS NOT MATERIALIZED (
                SELECT b.id, b.dim_id, b.period, b.bucket, i.val,
                       CASE WHEN b.doc ? 'mapped' THEN i.c1 ELSE m.mapped_c1 END AS c1,
                       CASE WHEN b.doc ? 'mapped' THEN i.c2 ELSE m.mapped_c2 END AS c2
                FROM base b
                CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(c1 text, c2 text, val float8)
                LEFT JOIN LATERAL (
                    SELECT mapped_c1, mapped_c2 FROM w10_r_map m
                    WHERE m.kind = b.kind AND m.raw_c1 = i.c1 AND m.raw_c2 = i.c2
                      AND m.mapped_c1 IS NOT NULL AND NOT (b.doc ? 'mapped')
                    LIMIT 1
                ) m ON true
            ),
            arms AS (
                SELECT id, dim_id, period, bucket, c1, c2, avg(val) AS val, count(*) AS n
                FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5, 6
                UNION ALL
                SELECT id, dim_id, period, bucket, c1, NULL::text AS c2, avg(val) AS val, count(*) AS n
                FROM mapped WHERE c1 IS NOT NULL GROUP BY 1, 2, 3, 4, 5
                UNION ALL
                SELECT b.id, b.dim_id, b.period, b.bucket, NULL::text AS c1, NULL::text AS c2, avg(i.val) AS val, count(*) AS n
                FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(c1 text, c2 text, val float8)
                GROUP BY 1, 2, 3, 4
            )
            SELECT period, bucket, c1, c2, avg(val) AS avg_val, sum(n) AS total_n,
                   count(DISTINCT id) AS facts, count(DISTINCT dim_id) AS dims
            FROM arms GROUP BY 1, 2, 3, 4
            ORDER BY 1, 2, 3 NULLS FIRST, 4 NULLS FIRST
        $$),
        'lax $.** ? (@."Custom Plan Provider" == "Sift Two-Level Aggregate")'
    ) AS n
) q;

SELECT value = 0 AS reg2_zero_preagg_traversals
FROM sift._test_read_stats(false)
WHERE key = 'preagg_source_traversals';

DROP TABLE w10_r_facts, w10_r_map, w10_r_dim;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
