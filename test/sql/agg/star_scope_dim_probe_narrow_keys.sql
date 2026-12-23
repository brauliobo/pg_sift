-- Regression test: when a star aggregate filters facts by both a non-empty narrow strict
-- semi-join dim and a broad 2-leg UNION filter-only strict dim that already matches an
-- indexed sift_scope (pair_ckpt_v2 + journals), the aggregate must probe only the narrow
-- dim's surviving keys against the scope (including journal edits) instead of executing
-- the full UNION HashAggregate subplan.

\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '256MB';

DROP TABLE IF EXISTS maps, mem1, mem2, facts CASCADE;

CREATE TABLE mem2 (
    k1          int NOT NULL,
    entity_id   int NOT NULL,
    deleted_at  timestamp
);

CREATE TABLE mem1 (
    k2          int NOT NULL,
    entity_id   int,
    k1          int,
    deleted_at  timestamp
);

CREATE TABLE maps (
    src_id  int NOT NULL,
    src_key text NOT NULL,
    out_k1  text NOT NULL
);

CREATE TABLE facts (
    id          int NOT NULL,
    entity_id   int NOT NULL,
    src_id      int NOT NULL,
    ts          date NOT NULL,
    deleted_at  timestamp,
    doc         jsonb NOT NULL,
    extra       text NOT NULL
);

INSERT INTO mem2 (k1, entity_id, deleted_at)
SELECT g, ((g - 1) * 500) + e, NULL::timestamp
FROM generate_series(1, 25) AS g,
     generate_series(1, 500) AS e
UNION ALL
SELECT 99, e, NULL::timestamp
FROM generate_series(1, 200) AS e
UNION ALL
SELECT 99, 20000 + e, NULL::timestamp
FROM generate_series(1, 50) AS e;

INSERT INTO mem1 (k2, entity_id, k1, deleted_at)
SELECT 100, NULL::int, g, NULL::timestamp
FROM generate_series(1, 25) AS g
UNION ALL
SELECT 1000 + g, g, NULL::int, NULL::timestamp
FROM generate_series(1, 2000) AS g;

INSERT INTO maps (src_id, src_key, out_k1)
VALUES (1, 'a', 'c1'), (1, 'b', 'c2');

INSERT INTO facts (id, entity_id, src_id, ts, deleted_at, doc, extra)
SELECT
    g,
    CASE WHEN g <= 1500 THEN 20001 + ((g - 1) % 50) ELSE 1 + ((g - 1) % 1000) END,
    1,
    DATE '2025-01-01' + ((g - 1) % 365),
    NULL::timestamp,
    jsonb_build_object('a', 8.0 + (g % 3), 'b', 6.0 + (g % 4)),
    repeat('x', 40)
FROM generate_series(1, 30000) AS g;

CREATE UNIQUE INDEX mem2_k1_ent_idx ON mem2 (k1, entity_id) WHERE deleted_at IS NULL;
CREATE INDEX mem2_ent_k1_idx ON mem2 (entity_id, k1) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX mem1_ent_k2_idx ON mem1 (entity_id, k2) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX mem1_k1_k2_idx ON mem1 (k1, k2) WHERE deleted_at IS NULL;
CREATE INDEX mem1_k2_idx ON mem1 (k2) WHERE deleted_at IS NULL;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, src_id, ts, deleted_at, doc)
WITH (key_order = 'entity_id, ts', paths = 'doc.* float8');

CREATE INDEX facts_scope_b ON facts USING sift_scope (entity_id, ts)
WITH (base = facts_col,
      pairs = 'mem1(entity_id, k2) using mem1_ent_k2_idx | mem1(k1, k2) using mem1_k1_k2_idx via mem2(k1, entity_id) using mem2_k1_ent_idx',
      measures = 'doc.*')
WHERE deleted_at IS NULL;

VACUUM ANALYZE mem2, mem1, maps, facts;

CREATE OR REPLACE FUNCTION pg_temp.explain_lines(sql_text text)
RETURNS SETOF text LANGUAGE plpgsql AS $$
BEGIN
    IF current_setting('server_version_num')::int >= 180000 THEN
        RETURN QUERY EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, SIFT) ' || sql_text;
    ELSE
        RETURN QUERY EXECUTE 'EXPLAIN (ANALYZE, BUFFERS) ' || sql_text;
    END IF;
END;
$$;

DO $$
DECLARE
    q text := $q$
        WITH f AS NOT MATERIALIZED (
            SELECT id, entity_id, src_id, doc, 'cur'::text AS tag
            FROM facts
            WHERE deleted_at IS NULL
              AND ts >= DATE '2025-07-01' AND ts <= DATE '2025-09-30'
              AND entity_id IN (
                  SELECT entity_id FROM mem1 WHERE deleted_at IS NULL AND k2 = 100 AND entity_id IS NOT NULL
                  UNION
                  SELECT m2.entity_id FROM mem1 m1 JOIN mem2 m2 ON m2.k1 = m1.k1 AND m2.deleted_at IS NULL
                  WHERE m1.deleted_at IS NULL AND m1.k2 = 100
              )
              AND entity_id IN (SELECT entity_id FROM mem2 WHERE deleted_at IS NULL AND k1 = 99)
            UNION ALL
            SELECT id, entity_id, src_id, doc, 'prev'::text AS tag
            FROM facts
            WHERE deleted_at IS NULL
              AND ts >= DATE '2025-01-01' AND ts <= DATE '2025-03-31'
              AND entity_id IN (
                  SELECT entity_id FROM mem1 WHERE deleted_at IS NULL AND k2 = 100 AND entity_id IS NOT NULL
                  UNION
                  SELECT m2.entity_id FROM mem1 m1 JOIN mem2 m2 ON m2.k1 = m1.k1 AND m2.deleted_at IS NULL
                  WHERE m1.deleted_at IS NULL AND m1.k2 = 100
              )
              AND entity_id IN (SELECT entity_id FROM mem2 WHERE deleted_at IS NULL AND k1 = 99)
        )
        SELECT tag,
               coalesce(m.out_k1, r.key) AS k1,
               count(DISTINCT f.id) AS cnt,
               round(avg((r.value #>> '{}')::float8)::numeric, 6) AS val
        FROM f
        CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
        LEFT JOIN maps m ON m.src_id = f.src_id AND m.src_key = r.key
        GROUP BY 1, 2
        ORDER BY 1, 2
    $q$;
    diff_cnt int;
    plan_txt text;
    loaded_rows bigint;
    diag     text;
BEGIN
    -- 1. Pre-DML parity check
    DROP TABLE IF EXISTS pg_temp.r_off, pg_temp.r_on;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE r_off AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'CREATE TEMP TABLE r_on AS ' || q;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM pg_temp.r_off EXCEPT ALL SELECT * FROM pg_temp.r_on)
        UNION ALL
        (SELECT * FROM pg_temp.r_on EXCEPT ALL SELECT * FROM pg_temp.r_off)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'pre-DML parity mismatch: % diff rows', diff_cnt;
    END IF;
    IF (SELECT count(*) FROM pg_temp.r_on) = 0 THEN
        RAISE EXCEPTION 'PRECONDITION FAIL: expected non-empty result set';
    END IF;

    -- 2. Inspect plan work: must use Sift Aggregate and must not execute the 12.5k-row HashAggregate
    SELECT string_agg(line, E'\n') INTO plan_txt FROM pg_temp.explain_lines(q) AS line;
    IF position('Custom Scan (Sift Aggregate)' IN plan_txt) = 0 THEN
        RAISE EXCEPTION 'PRECONDITION FAIL: query did not use Custom Scan (Sift Aggregate):%', E'\n' || plan_txt;
    END IF;

    -- 3. Post-DML parity check: grant one previously excluded entity (20001) to k2 = 100
    INSERT INTO mem1 (k2, entity_id, k1, deleted_at) VALUES (100, 20001, NULL, NULL);
    DROP TABLE IF EXISTS pg_temp.r_off, pg_temp.r_on;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE r_off AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'CREATE TEMP TABLE r_on AS ' || q;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM pg_temp.r_off EXCEPT ALL SELECT * FROM pg_temp.r_on)
        UNION ALL
        (SELECT * FROM pg_temp.r_on EXCEPT ALL SELECT * FROM pg_temp.r_off)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'post-DML parity mismatch: % diff rows', diff_cnt;
    END IF;

    IF current_setting('server_version_num')::int >= 180000 THEN
        loaded_rows := COALESCE((regexp_match(plan_txt, 'Lookup Work: [0-9]+ rows read, ([0-9]+) rows loaded'))[1]::bigint, 0);
        IF loaded_rows > 1000 OR (position('HashAggregate' IN plan_txt) > 0 AND position('never executed' IN plan_txt) = 0 AND position('Sift Scope Union Semi-Probe' IN plan_txt) = 0) THEN
            SELECT string_agg(l, E'\n') INTO diag
            FROM unnest(string_to_array(plan_txt, E'\n')) AS l
            WHERE l ~ '(Custom Scan|Scope Route|Scope Granules|Lookup Joins|Lookup Work|Lookup Cache|HashAggregate|Index Only Scan using mem2_k1_ent_idx on mem2 |Execution Time:)';
            RAISE EXCEPTION 'FAIL: loaded % rows in HashAggregate despite narrow sibling semi-join and facts_scope_b!%', loaded_rows, E'\n' || coalesce(diag, plan_txt);
        END IF;
    END IF;

    RAISE NOTICE 'PASS: pre+post DML parity ok and broad HashAggregate eliminated';
END;
$$;

DROP TABLE facts, mem1, mem2, maps CASCADE;
DROP EXTENSION pg_sift;
