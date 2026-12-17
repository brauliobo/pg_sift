-- Wave 10 Lane w10-b3 (Track B Streamed Multi-Arm: B9-B18)
-- Verifies:
--   B9/B10/B11/B12/B17: 3-arm rollup hierarchy, bulk batch staging, out-of-order retirement, direct vector merge
--   B13: dynamic worker cell storage on 65 and 129 distinct elements/fact
--   B14: worker-owned continuation state on a 2,049-element fact (> SIFT_VEC_LEN)
--   B15: constant arm labels + prebound unique-spine projections (INNER and LEFT JOIN)
--   B16: bounded partial segment flush when outer groups exceed 2,048
--   B18: dictionary expansion carrying parent selection + dict codes
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET timezone = 'UTC';
SET work_mem = '32MB';

CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE OR REPLACE FUNCTION pg_temp.w10_b3_parity(q text, threads int)
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    d int;
BEGIN
    EXECUTE 'DROP TABLE IF EXISTS _sift_b3, _pg_b3';
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'SET LOCAL enable_indexscan = off';
    EXECUTE 'SET LOCAL enable_indexonlyscan = off';
    EXECUTE 'SET LOCAL enable_bitmapscan = off';
    EXECUTE 'SET LOCAL sift.parallel_scan = ' || CASE WHEN threads > 1 THEN 'on' ELSE 'off' END;
    EXECUTE 'SET LOCAL max_parallel_workers_per_gather = ' || CASE WHEN threads > 1 THEN (threads - 1)::text ELSE '0' END;
    EXECUTE 'CREATE TEMP TABLE _sift_b3 ON COMMIT DROP AS ' || q;

    EXECUTE 'SET LOCAL sift.enable_agg = off';
    EXECUTE 'SET LOCAL enable_seqscan = on';
    EXECUTE 'SET LOCAL enable_indexscan = on';
    EXECUTE 'SET LOCAL enable_indexonlyscan = on';
    EXECUTE 'SET LOCAL enable_bitmapscan = on';
    EXECUTE 'SET LOCAL max_parallel_workers_per_gather = 0';
    EXECUTE 'CREATE TEMP TABLE _pg_b3 ON COMMIT DROP AS ' || q;

    SELECT count(*) INTO d FROM (
        (SELECT * FROM _sift_b3 EXCEPT ALL SELECT * FROM _pg_b3)
        UNION ALL
        (SELECT * FROM _pg_b3 EXCEPT ALL SELECT * FROM _sift_b3)
    ) x;
    RETURN CASE WHEN d = 0 THEN 'OK' ELSE 'DIFF(' || d || ')' END;
END $$;

CREATE OR REPLACE FUNCTION pg_temp.w10_b3_plan(q text, threads int)
RETURNS TABLE (streamed_arms int, par_batches bigint, used_sift bool) LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = on';
    EXECUTE 'SET LOCAL enable_seqscan = off';
    EXECUTE 'SET LOCAL enable_indexscan = off';
    EXECUTE 'SET LOCAL enable_indexonlyscan = off';
    EXECUTE 'SET LOCAL enable_bitmapscan = off';
    EXECUTE 'SET LOCAL sift.parallel_scan = ' || CASE WHEN threads > 1 THEN 'on' ELSE 'off' END;
    EXECUTE 'SET LOCAL max_parallel_workers_per_gather = ' || CASE WHEN threads > 1 THEN (threads - 1)::text ELSE '0' END;
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
    RETURN QUERY
    WITH RECURSIVE nodes(n) AS (
        SELECT j -> 0 -> 'Plan'
        UNION ALL
        SELECT c FROM nodes, jsonb_array_elements(COALESCE(n -> 'Plans', '[]'::jsonb)) c
    )
    SELECT COALESCE(max((n ->> 'Streamed Arms')::int), 0),
           COALESCE(max((n ->> 'Parallel Stream Batches')::bigint), 0),
           bool_or((n ->> 'Custom Plan Provider') LIKE 'Sift%')
    FROM nodes;
END $$;

-- Shared dimension, lookup map & unique spine tables
CREATE TABLE w10_b3_ent (id int PRIMARY KEY, kind text NOT NULL, region text NOT NULL);
INSERT INTO w10_b3_ent
SELECT i, CASE WHEN i % 2 = 0 THEN 'a' ELSE 'b' END, 'r' || (i % 3)
FROM generate_series(1, 6) i;

CREATE TABLE w10_b3_map (
    id int PRIMARY KEY,
    kind text NOT NULL,
    cat text NOT NULL,
    sub text NOT NULL,
    mcat text,
    msub text,
    UNIQUE (kind, cat, sub)
);
INSERT INTO w10_b3_map
SELECT i,
       CASE WHEN i % 2 = 0 THEN 'a' ELSE 'b' END,
       'c' || (i / 2),
       's' || (i / 2),
       'mc' || (i / 2),
       'ms' || (i / 2)
FROM generate_series(0, 40) i;

CREATE TABLE w10_b3_spine (
    entity_id int PRIMARY KEY,
    spine_label text NOT NULL,
    spine_grp int NOT NULL
);
INSERT INTO w10_b3_spine
SELECT i, 'sp_' || i, (i % 2) + 1
FROM generate_series(1, 8) i;

VACUUM (FREEZE, ANALYZE) w10_b3_ent, w10_b3_map, w10_b3_spine;
CREATE INDEX w10_b3_ent_sift ON w10_b3_ent USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX w10_b3_map_sift ON w10_b3_map USING sift_col (id) WITH (track_changes = 'id');

-- 1) B9/B10/B11/B12/B17 + B13 (65 and 129 distinct elements/fact) + B15 (constant labels + unique spine)
CREATE TABLE w10_b3_facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    bucket date NOT NULL,
    doc jsonb NOT NULL
);

INSERT INTO w10_b3_facts
SELECT g,
       (g % 6) + 1,
       DATE '2025-01-01' + (g % 10),
       jsonb_build_object(
           'mapped', '1',
           'items',
           (SELECT jsonb_agg(jsonb_build_object(
               'cat', 'c' || (e % 4),
               'sub', 's' || (e % 8),
               'score', ((g + e) % 10 + 1)::float8
           )) FROM generate_series(1, 8) e)
       )
FROM generate_series(1, 2000) g;

INSERT INTO w10_b3_facts VALUES (
    10001, 1, DATE '2025-01-05',
    jsonb_build_object(
        'mapped', '1',
        'items',
        (SELECT jsonb_agg(jsonb_build_object(
            'cat', 'c65_' || (e % 13),
            'sub', 's65_' || e,
            'score', (e % 7 + 1)::float8
        )) FROM generate_series(1, 65) e)
    )
);

INSERT INTO w10_b3_facts VALUES (
    10002, 2, DATE '2025-01-06',
    jsonb_build_object(
        'mapped', '1',
        'items',
        (SELECT jsonb_agg(jsonb_build_object(
            'cat', 'c129_' || (e % 17),
            'sub', 's129_' || e,
            'score', (e % 9 + 1)::float8
        )) FROM generate_series(1, 129) e)
    )
);

VACUUM (FREEZE, ANALYZE) w10_b3_facts;
CREATE INDEX w10_b3_facts_sift ON w10_b3_facts USING sift_col (entity_id, bucket, id, doc)
    WITH (paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, score float8}',
          list_lookup = 'doc.items: entity_id -> w10_b3_ent(id, kind) | w10_b3_map(kind, cat=cat, sub=sub) -> (mcat, msub) where mcat IS NOT NULL bypass doc.mapped');
ANALYZE w10_b3_facts;

-- 3-arm rollup (B9/B10/B11/B12/B13/B17)
SELECT pg_temp.w10_b3_parity($q$
WITH base AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, e.kind, f.bucket, f.doc
    FROM w10_b3_facts f
    JOIN w10_b3_ent e ON e.id = f.entity_id
),
mapped AS NOT MATERIALIZED (
    SELECT b.id, b.entity_id, b.bucket, i.score,
           CASE WHEN b.doc ? 'mapped' THEN i.cat ELSE m.mcat END AS cat,
           CASE WHEN b.doc ? 'mapped' THEN i.sub ELSE m.msub END AS sub
    FROM base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(cat text, sub text, score float8)
    LEFT JOIN LATERAL (
        SELECT mcat, msub FROM w10_b3_map m
        WHERE m.kind = b.kind AND m.cat = i.cat AND m.sub = i.sub AND m.mcat IS NOT NULL AND NOT (b.doc ? 'mapped')
        LIMIT 1
    ) m ON true
),
arms AS (
    SELECT id, entity_id, bucket, cat, sub, avg(score) AS score, count(*) AS n
    FROM mapped WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 4, 5
    UNION ALL
    SELECT id, entity_id, bucket, cat, NULL::text AS sub, avg(score) AS score, count(*) AS n
    FROM mapped WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 4
    UNION ALL
    SELECT b.id, b.entity_id, b.bucket, NULL::text AS cat, NULL::text AS sub, avg(i.score) AS score, count(*) AS n
    FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(cat text, sub text, score float8)
    GROUP BY 1, 2, 3
)
SELECT bucket, cat, sub, round(avg(score)::numeric, 6) AS avg_score, sum(n) AS total_n, count(DISTINCT id) AS n_facts
FROM arms
GROUP BY 1, 2, 3
$q$, 4) AS rollup_65_129_parity;

SELECT streamed_arms = 3 AS arms_ok, par_batches > 0 AS par_ok
FROM pg_temp.w10_b3_plan($q$
WITH base AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, e.kind, f.bucket, f.doc
    FROM w10_b3_facts f
    JOIN w10_b3_ent e ON e.id = f.entity_id
),
mapped AS NOT MATERIALIZED (
    SELECT b.id, b.entity_id, b.bucket, i.score,
           CASE WHEN b.doc ? 'mapped' THEN i.cat ELSE m.mcat END AS cat,
           CASE WHEN b.doc ? 'mapped' THEN i.sub ELSE m.msub END AS sub
    FROM base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(cat text, sub text, score float8)
    LEFT JOIN LATERAL (
        SELECT mcat, msub FROM w10_b3_map m
        WHERE m.kind = b.kind AND m.cat = i.cat AND m.sub = i.sub AND m.mcat IS NOT NULL AND NOT (b.doc ? 'mapped')
        LIMIT 1
    ) m ON true
),
arms AS (
    SELECT id, entity_id, bucket, cat, sub, avg(score) AS score, count(*) AS n
    FROM mapped WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 4, 5
    UNION ALL
    SELECT id, entity_id, bucket, cat, NULL::text AS sub, avg(score) AS score, count(*) AS n
    FROM mapped WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 4
    UNION ALL
    SELECT b.id, b.entity_id, b.bucket, NULL::text AS cat, NULL::text AS sub, avg(i.score) AS score, count(*) AS n
    FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(cat text, sub text, score float8)
    GROUP BY 1, 2, 3
)
SELECT bucket, cat, sub, round(avg(score)::numeric, 6) AS avg_score, sum(n) AS total_n, count(DISTINCT id) AS n_facts
FROM arms
GROUP BY 1, 2, 3
$q$, 4);

-- B15: Constant arm labels + prebound unique-spine INNER JOIN and LEFT JOIN
SELECT pg_temp.w10_b3_parity($q$
WITH base AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, e.kind, f.bucket, f.doc
    FROM w10_b3_facts f
    JOIN w10_b3_ent e ON e.id = f.entity_id
),
mapped AS NOT MATERIALIZED (
    SELECT b.id, b.entity_id, b.bucket, i.score,
           CASE WHEN b.doc ? 'mapped' THEN i.cat ELSE m.mcat END AS cat,
           CASE WHEN b.doc ? 'mapped' THEN i.sub ELSE m.msub END AS sub
    FROM base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(cat text, sub text, score float8)
    LEFT JOIN LATERAL (
        SELECT mcat, msub FROM w10_b3_map m
        WHERE m.kind = b.kind AND m.cat = i.cat AND m.sub = i.sub AND m.mcat IS NOT NULL AND NOT (b.doc ? 'mapped')
        LIMIT 1
    ) m ON true
),
arms AS (
    SELECT id, entity_id, bucket, 'detail'::text AS lvl, cat, sub, avg(score) AS score, count(*) AS n
    FROM mapped WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 5, 6
    UNION ALL
    SELECT id, entity_id, bucket, 'category'::text AS lvl, cat, NULL::text AS sub, avg(score) AS score, count(*) AS n
    FROM mapped WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 5
    UNION ALL
    SELECT b.id, b.entity_id, b.bucket, 'overall'::text AS lvl, NULL::text AS cat, NULL::text AS sub, avg(i.score) AS score, count(*) AS n
    FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(cat text, sub text, score float8)
    GROUP BY 1, 2, 3
)
SELECT s.spine_label, s.spine_grp, a.bucket, a.lvl, a.cat,
       round(avg(a.score)::numeric, 6) AS avg_score, sum(a.n) AS total_n, count(DISTINCT a.id) AS n_facts
FROM w10_b3_spine s
JOIN arms a ON a.entity_id = s.entity_id
GROUP BY 1, 2, 3, 4, 5
$q$, 4) AS const_inner_spine_parity;

SELECT streamed_arms = 3 AS arms_ok, par_batches > 0 AS par_ok
FROM pg_temp.w10_b3_plan($q$
WITH base AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, e.kind, f.bucket, f.doc
    FROM w10_b3_facts f
    JOIN w10_b3_ent e ON e.id = f.entity_id
),
mapped AS NOT MATERIALIZED (
    SELECT b.id, b.entity_id, b.bucket, i.score,
           CASE WHEN b.doc ? 'mapped' THEN i.cat ELSE m.mcat END AS cat,
           CASE WHEN b.doc ? 'mapped' THEN i.sub ELSE m.msub END AS sub
    FROM base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(cat text, sub text, score float8)
    LEFT JOIN LATERAL (
        SELECT mcat, msub FROM w10_b3_map m
        WHERE m.kind = b.kind AND m.cat = i.cat AND m.sub = i.sub AND m.mcat IS NOT NULL AND NOT (b.doc ? 'mapped')
        LIMIT 1
    ) m ON true
),
arms AS (
    SELECT id, entity_id, bucket, 'detail'::text AS lvl, cat, sub, avg(score) AS score, count(*) AS n
    FROM mapped WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 5, 6
    UNION ALL
    SELECT id, entity_id, bucket, 'category'::text AS lvl, cat, NULL::text AS sub, avg(score) AS score, count(*) AS n
    FROM mapped WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 5
    UNION ALL
    SELECT b.id, b.entity_id, b.bucket, 'overall'::text AS lvl, NULL::text AS cat, NULL::text AS sub, avg(i.score) AS score, count(*) AS n
    FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(cat text, sub text, score float8)
    GROUP BY 1, 2, 3
)
SELECT s.spine_label, s.spine_grp, a.bucket, a.lvl, a.cat,
       round(avg(a.score)::numeric, 6) AS avg_score, sum(a.n) AS total_n, count(DISTINCT a.id) AS n_facts
FROM w10_b3_spine s
JOIN arms a ON a.entity_id = s.entity_id
GROUP BY 1, 2, 3, 4, 5
$q$, 4);

-- LEFT JOIN to unique spine (spine rows 7 and 8 are unmatched)
SELECT pg_temp.w10_b3_parity($q$
WITH base AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, e.kind, f.bucket, f.doc
    FROM w10_b3_facts f
    JOIN w10_b3_ent e ON e.id = f.entity_id
),
mapped AS NOT MATERIALIZED (
    SELECT b.id, b.entity_id, b.bucket, i.score,
           CASE WHEN b.doc ? 'mapped' THEN i.cat ELSE m.mcat END AS cat,
           CASE WHEN b.doc ? 'mapped' THEN i.sub ELSE m.msub END AS sub
    FROM base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(cat text, sub text, score float8)
    LEFT JOIN LATERAL (
        SELECT mcat, msub FROM w10_b3_map m
        WHERE m.kind = b.kind AND m.cat = i.cat AND m.sub = i.sub AND m.mcat IS NOT NULL AND NOT (b.doc ? 'mapped')
        LIMIT 1
    ) m ON true
),
arms AS (
    SELECT id, entity_id, bucket, 'detail'::text AS lvl, cat, avg(score) AS score, count(*) AS n
    FROM mapped WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 5
    UNION ALL
    SELECT b.id, b.entity_id, b.bucket, 'overall'::text AS lvl, NULL::text AS cat, avg(i.score) AS score, count(*) AS n
    FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(cat text, sub text, score float8)
    GROUP BY 1, 2, 3
)
SELECT s.spine_label, a.bucket, a.lvl, a.cat, round(avg(a.score)::numeric, 6) AS avg_score, sum(a.n) AS total_n
FROM w10_b3_spine s
LEFT JOIN arms a ON a.entity_id = s.entity_id
GROUP BY 1, 2, 3, 4
$q$, 4) AS const_left_spine_parity;

SELECT streamed_arms = 2 AS arms_ok, par_batches > 0 AS par_ok
FROM pg_temp.w10_b3_plan($q$
WITH base AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, e.kind, f.bucket, f.doc
    FROM w10_b3_facts f
    JOIN w10_b3_ent e ON e.id = f.entity_id
),
mapped AS NOT MATERIALIZED (
    SELECT b.id, b.entity_id, b.bucket, i.score,
           CASE WHEN b.doc ? 'mapped' THEN i.cat ELSE m.mcat END AS cat,
           CASE WHEN b.doc ? 'mapped' THEN i.sub ELSE m.msub END AS sub
    FROM base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(cat text, sub text, score float8)
    LEFT JOIN LATERAL (
        SELECT mcat, msub FROM w10_b3_map m
        WHERE m.kind = b.kind AND m.cat = i.cat AND m.sub = i.sub AND m.mcat IS NOT NULL AND NOT (b.doc ? 'mapped')
        LIMIT 1
    ) m ON true
),
arms AS (
    SELECT id, entity_id, bucket, 'detail'::text AS lvl, cat, avg(score) AS score, count(*) AS n
    FROM mapped WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 5
    UNION ALL
    SELECT b.id, b.entity_id, b.bucket, 'overall'::text AS lvl, NULL::text AS cat, avg(i.score) AS score, count(*) AS n
    FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(cat text, sub text, score float8)
    GROUP BY 1, 2, 3
)
SELECT s.spine_label, a.bucket, a.lvl, a.cat, round(avg(a.score)::numeric, 6) AS avg_score, sum(a.n) AS total_n
FROM w10_b3_spine s
LEFT JOIN arms a ON a.entity_id = s.entity_id
GROUP BY 1, 2, 3, 4
$q$, 4);

-- 2) B14: Oversized 2,049-element fact (> SIFT_VEC_LEN) staying parallel with exact PG parity
CREATE TABLE w10_b3_bigfact (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    bucket date NOT NULL,
    doc jsonb NOT NULL
);

INSERT INTO w10_b3_bigfact VALUES (
    1, 1, DATE '2025-02-01',
    jsonb_build_object(
        'mapped', '1',
        'items',
        (SELECT jsonb_agg(jsonb_build_object(
            'cat', 'bc' || (e % 12),
            'sub', 'bs' || (e % 150),
            'score', ((e % 20) + 1)::float8
        )) FROM generate_series(1, 2049) e)
    )
);

INSERT INTO w10_b3_bigfact
SELECT g, (g % 6) + 1, DATE '2025-02-02',
       jsonb_build_object(
           'mapped', '1',
           'items',
           (SELECT jsonb_agg(jsonb_build_object(
               'cat', 'bc' || (e % 5),
               'sub', 'bs' || (e % 10),
               'score', ((g + e) % 10 + 1)::float8
           )) FROM generate_series(1, 10) e)
       )
FROM generate_series(2, 400) g;

VACUUM (FREEZE, ANALYZE) w10_b3_bigfact;
CREATE INDEX w10_b3_bigfact_sift ON w10_b3_bigfact USING sift_col (entity_id, bucket, id, doc)
    WITH (paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, score float8}',
          list_lookup = 'doc.items: entity_id -> w10_b3_ent(id, kind) | w10_b3_map(kind, cat=cat, sub=sub) -> (mcat, msub) where mcat IS NOT NULL bypass doc.mapped');
ANALYZE w10_b3_bigfact;

SELECT pg_temp.w10_b3_parity($q$
WITH base AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, e.kind, f.bucket, f.doc
    FROM w10_b3_bigfact f
    JOIN w10_b3_ent e ON e.id = f.entity_id
),
mapped AS NOT MATERIALIZED (
    SELECT b.id, b.entity_id, b.bucket, i.score,
           CASE WHEN b.doc ? 'mapped' THEN i.cat ELSE m.mcat END AS cat,
           CASE WHEN b.doc ? 'mapped' THEN i.sub ELSE m.msub END AS sub
    FROM base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(cat text, sub text, score float8)
    LEFT JOIN LATERAL (
        SELECT mcat, msub FROM w10_b3_map m
        WHERE m.kind = b.kind AND m.cat = i.cat AND m.sub = i.sub AND m.mcat IS NOT NULL AND NOT (b.doc ? 'mapped')
        LIMIT 1
    ) m ON true
),
arms AS (
    SELECT id, entity_id, bucket, cat, sub, avg(score) AS score, count(*) AS n
    FROM mapped WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 4, 5
    UNION ALL
    SELECT id, entity_id, bucket, cat, NULL::text AS sub, avg(score) AS score, count(*) AS n
    FROM mapped WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 4
    UNION ALL
    SELECT b.id, b.entity_id, b.bucket, NULL::text AS cat, NULL::text AS sub, avg(i.score) AS score, count(*) AS n
    FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(cat text, sub text, score float8)
    GROUP BY 1, 2, 3
)
SELECT bucket, cat, sub, round(avg(score)::numeric, 6) AS avg_score, sum(n) AS total_n, count(DISTINCT id) AS n_facts
FROM arms
GROUP BY 1, 2, 3
$q$, 4) AS bigfact_2049_parity;

SELECT streamed_arms = 3 AS arms_ok, par_batches > 0 AS par_ok
FROM pg_temp.w10_b3_plan($q$
WITH base AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, e.kind, f.bucket, f.doc
    FROM w10_b3_bigfact f
    JOIN w10_b3_ent e ON e.id = f.entity_id
),
mapped AS NOT MATERIALIZED (
    SELECT b.id, b.entity_id, b.bucket, i.score,
           CASE WHEN b.doc ? 'mapped' THEN i.cat ELSE m.mcat END AS cat,
           CASE WHEN b.doc ? 'mapped' THEN i.sub ELSE m.msub END AS sub
    FROM base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(cat text, sub text, score float8)
    LEFT JOIN LATERAL (
        SELECT mcat, msub FROM w10_b3_map m
        WHERE m.kind = b.kind AND m.cat = i.cat AND m.sub = i.sub AND m.mcat IS NOT NULL AND NOT (b.doc ? 'mapped')
        LIMIT 1
    ) m ON true
),
arms AS (
    SELECT id, entity_id, bucket, cat, sub, avg(score) AS score, count(*) AS n
    FROM mapped WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 4, 5
    UNION ALL
    SELECT id, entity_id, bucket, cat, NULL::text AS sub, avg(score) AS score, count(*) AS n
    FROM mapped WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 4
    UNION ALL
    SELECT b.id, b.entity_id, b.bucket, NULL::text AS cat, NULL::text AS sub, avg(i.score) AS score, count(*) AS n
    FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(cat text, sub text, score float8)
    GROUP BY 1, 2, 3
)
SELECT bucket, cat, sub, round(avg(score)::numeric, 6) AS avg_score, sum(n) AS total_n, count(DISTINCT id) AS n_facts
FROM arms
GROUP BY 1, 2, 3
$q$, 4);

-- 3) B16: >2,048 distinct outer groups in partial aggregation (segment flush without discard/replay)
CREATE TABLE w10_b3_manygrp (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    bucket date NOT NULL,
    doc jsonb NOT NULL
);

INSERT INTO w10_b3_manygrp
SELECT g, (g % 6) + 1, DATE '2025-03-01' + (g % 30),
       jsonb_build_object(
           'mapped', '1',
           'items',
           (SELECT jsonb_agg(jsonb_build_object(
               'cat', 'mc' || ((g * 6 + e) % 100),
               'sub', 'ms' || (g * 6 + e),
               'score', ((g + e) % 10 + 1)::float8
           )) FROM generate_series(1, 6) e)
       )
FROM generate_series(1, 1500) g;

VACUUM (FREEZE, ANALYZE) w10_b3_manygrp;
CREATE INDEX w10_b3_manygrp_sift ON w10_b3_manygrp USING sift_col (entity_id, bucket, id, doc)
    WITH (paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, score float8}',
          list_lookup = 'doc.items: entity_id -> w10_b3_ent(id, kind) | w10_b3_map(kind, cat=cat, sub=sub) -> (mcat, msub) where mcat IS NOT NULL bypass doc.mapped');
ANALYZE w10_b3_manygrp;

SELECT pg_temp.w10_b3_parity($q$
WITH base AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, e.kind, f.bucket, f.doc
    FROM w10_b3_manygrp f
    JOIN w10_b3_ent e ON e.id = f.entity_id
),
mapped AS NOT MATERIALIZED (
    SELECT b.id, b.entity_id, b.bucket, i.score,
           CASE WHEN b.doc ? 'mapped' THEN i.cat ELSE m.mcat END AS cat,
           CASE WHEN b.doc ? 'mapped' THEN i.sub ELSE m.msub END AS sub
    FROM base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(cat text, sub text, score float8)
    LEFT JOIN LATERAL (
        SELECT mcat, msub FROM w10_b3_map m
        WHERE m.kind = b.kind AND m.cat = i.cat AND m.sub = i.sub AND m.mcat IS NOT NULL AND NOT (b.doc ? 'mapped')
        LIMIT 1
    ) m ON true
),
arms AS (
    SELECT id, entity_id, bucket, cat, sub, avg(score) AS score, count(*) AS n
    FROM mapped WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 4, 5
    UNION ALL
    SELECT id, entity_id, bucket, cat, NULL::text AS sub, avg(score) AS score, count(*) AS n
    FROM mapped WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 4
    UNION ALL
    SELECT b.id, b.entity_id, b.bucket, NULL::text AS cat, NULL::text AS sub, avg(i.score) AS score, count(*) AS n
    FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(cat text, sub text, score float8)
    GROUP BY 1, 2, 3
)
SELECT bucket, cat, sub, round(avg(score)::numeric, 6) AS avg_score, sum(n) AS total_n, count(DISTINCT id) AS n_facts
FROM arms
GROUP BY 1, 2, 3
$q$, 4) AS many_groups_2700_parity;

SELECT streamed_arms = 3 AS arms_ok, par_batches > 0 AS par_ok
FROM pg_temp.w10_b3_plan($q$
WITH base AS NOT MATERIALIZED (
    SELECT f.id, f.entity_id, e.kind, f.bucket, f.doc
    FROM w10_b3_manygrp f
    JOIN w10_b3_ent e ON e.id = f.entity_id
),
mapped AS NOT MATERIALIZED (
    SELECT b.id, b.entity_id, b.bucket, i.score,
           CASE WHEN b.doc ? 'mapped' THEN i.cat ELSE m.mcat END AS cat,
           CASE WHEN b.doc ? 'mapped' THEN i.sub ELSE m.msub END AS sub
    FROM base b
    CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(cat text, sub text, score float8)
    LEFT JOIN LATERAL (
        SELECT mcat, msub FROM w10_b3_map m
        WHERE m.kind = b.kind AND m.cat = i.cat AND m.sub = i.sub AND m.mcat IS NOT NULL AND NOT (b.doc ? 'mapped')
        LIMIT 1
    ) m ON true
),
arms AS (
    SELECT id, entity_id, bucket, cat, sub, avg(score) AS score, count(*) AS n
    FROM mapped WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 4, 5
    UNION ALL
    SELECT id, entity_id, bucket, cat, NULL::text AS sub, avg(score) AS score, count(*) AS n
    FROM mapped WHERE cat IS NOT NULL GROUP BY 1, 2, 3, 4
    UNION ALL
    SELECT b.id, b.entity_id, b.bucket, NULL::text AS cat, NULL::text AS sub, avg(i.score) AS score, count(*) AS n
    FROM base b CROSS JOIN LATERAL jsonb_to_recordset(b.doc -> 'items') AS i(cat text, sub text, score float8)
    GROUP BY 1, 2, 3
)
SELECT bucket, cat, sub, round(avg(score)::numeric, 6) AS avg_score, sum(n) AS total_n, count(DISTINCT id) AS n_facts
FROM arms
GROUP BY 1, 2, 3
$q$, 4);

-- 4) B18: Dictionary expansion (jsonb_each_text) with direct dict codes + 2-key LEFT JOIN
CREATE TABLE w10_b3_dict (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    kv jsonb NOT NULL
);

CREATE TABLE w10_b3_dict_dim (
    entity_id int NOT NULL,
    k text NOT NULL,
    lbl text NOT NULL,
    UNIQUE (entity_id, k)
);

INSERT INTO w10_b3_dict_dim
SELECT e, 'k' || k, 'lbl_' || e || '_' || k
FROM generate_series(1, 6) e, generate_series(1, 10) k;

INSERT INTO w10_b3_dict
SELECT g, (g % 6) + 1,
       (SELECT jsonb_object_agg('k' || ((g + j) % 12 + 1), ((g + j) % 5 + 1)::text)
        FROM generate_series(1, 6) j)
FROM generate_series(1, 300) g;

VACUUM (FREEZE, ANALYZE) w10_b3_dict, w10_b3_dict_dim;
CREATE INDEX w10_b3_dict_sift ON w10_b3_dict USING sift_col (id, entity_id, kv)
    WITH (paths = 'kv.* astext');
ANALYZE w10_b3_dict;

SELECT pg_temp.w10_b3_parity($q$
SELECT kv.key, d.lbl, count(*) AS cnt
FROM w10_b3_dict f
CROSS JOIN LATERAL jsonb_each_text(f.kv) AS kv(key, val)
LEFT JOIN w10_b3_dict_dim d ON d.entity_id = f.entity_id AND d.k = kv.key
GROUP BY 1, 2
$q$, 4) AS dict_expansion_parity;

SELECT used_sift AS dict_sift_ok
FROM pg_temp.w10_b3_plan($q$
SELECT kv.key, d.lbl, count(*) AS cnt
FROM w10_b3_dict f
CROSS JOIN LATERAL jsonb_each_text(f.kv) AS kv(key, val)
LEFT JOIN w10_b3_dict_dim d ON d.entity_id = f.entity_id AND d.k = kv.key
GROUP BY 1, 2
$q$, 4);

DROP TABLE w10_b3_dict, w10_b3_dict_dim, w10_b3_manygrp, w10_b3_bigfact, w10_b3_facts, w10_b3_spine, w10_b3_map, w10_b3_ent;
DROP EXTENSION pg_sift;
