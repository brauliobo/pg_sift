-- Regression test: multi-relation UNION / HashAggregate dims with journaled leaves
-- must hit Lookup Cache on warm repeats and invalidate on INSERT, UPDATE, and DELETE
-- to any member relation.
SET sift.test_create_format1 = off;
\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '256MB';

CREATE TABLE dcmj_mem2 (
    k1          int NOT NULL,
    entity_id   int NOT NULL,
    deleted_at  timestamp
);

CREATE TABLE dcmj_mem1 (
    k2          int NOT NULL,
    entity_id   int NOT NULL,
    k1          int NOT NULL,
    deleted_at  timestamp
);

CREATE TABLE dcmj_maps (
    src_id  int NOT NULL,
    src_key text NOT NULL,
    tag     text NOT NULL
);

CREATE TABLE dcmj_facts (
    id          int NOT NULL,
    entity_id   int NOT NULL,
    src_id      int NOT NULL,
    ts          date NOT NULL,
    deleted_at  timestamp,
    doc         jsonb NOT NULL
);

INSERT INTO dcmj_mem2 (k1, entity_id, deleted_at)
SELECT g, ((g - 1) * 200) + e, NULL::timestamp
FROM generate_series(1, 20) AS g,
     generate_series(1, 200) AS e;

INSERT INTO dcmj_mem1 (k2, entity_id, k1, deleted_at)
SELECT 100, -g, g, NULL::timestamp
FROM generate_series(1, 20) AS g
UNION ALL
SELECT 1000 + g, g, -g, NULL::timestamp
FROM generate_series(1, 500) AS g;

INSERT INTO dcmj_maps (src_id, src_key, tag)
VALUES (1, 'a', 'c1'), (1, 'b', 'c2');

INSERT INTO dcmj_facts (id, entity_id, src_id, ts, deleted_at, doc)
SELECT
    g,
    CASE WHEN g <= 1000 THEN 20001 + ((g - 1) % 20) ELSE 1 + ((g - 1) % 1000) END,
    1,
    DATE '2025-01-01' + ((g - 1) % 365),
    NULL::timestamp,
    jsonb_build_object('a', 8.0 + (g % 3), 'b', 6.0 + (g % 4))
FROM generate_series(1, 10000) AS g;

CREATE UNIQUE INDEX dcmj_mem2_k1_ent_idx ON dcmj_mem2 (k1, entity_id) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX dcmj_mem1_ent_k2_idx ON dcmj_mem1 (entity_id, k2) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX dcmj_mem1_k1_k2_idx ON dcmj_mem1 (k1, k2) WHERE deleted_at IS NULL;
CREATE INDEX dcmj_mem1_k2_idx ON dcmj_mem1 (k2) WHERE deleted_at IS NULL;

CREATE INDEX dcmj_facts_col ON dcmj_facts USING sift_col (id, entity_id, src_id, ts, deleted_at, doc)
WITH (key_order = 'entity_id, ts', paths = 'doc.* float8');

CREATE INDEX dcmj_facts_scope ON dcmj_facts USING sift_scope (entity_id, ts)
WITH (base = dcmj_facts_col,
      pairs = 'dcmj_mem1(entity_id, k2) using dcmj_mem1_ent_k2_idx | dcmj_mem1(k1, k2) using dcmj_mem1_k1_k2_idx via dcmj_mem2(k1, entity_id) using dcmj_mem2_k1_ent_idx',
      measures = 'doc.*')
WHERE deleted_at IS NULL;

VACUUM ANALYZE dcmj_mem2, dcmj_mem1, dcmj_maps, dcmj_facts;

CREATE FUNCTION pg_temp.dcmj_query() RETURNS text LANGUAGE sql AS $$
    SELECT $q$
        WITH f AS NOT MATERIALIZED (
            SELECT id, entity_id, src_id, doc, 'cur'::text AS period
            FROM dcmj_facts
            WHERE deleted_at IS NULL
              AND ts >= DATE '2025-07-01' AND ts <= DATE '2025-09-30'
              AND entity_id IN (
                  SELECT entity_id FROM dcmj_mem1 WHERE deleted_at IS NULL AND k2 = 100 AND entity_id IS NOT NULL
                  UNION
                  SELECT m2.entity_id FROM dcmj_mem1 m1 JOIN dcmj_mem2 m2 ON m2.k1 = m1.k1 AND m2.deleted_at IS NULL
                  WHERE m1.deleted_at IS NULL AND m1.k2 = 100
              )
            UNION ALL
            SELECT id, entity_id, src_id, doc, 'prev'::text AS period
            FROM dcmj_facts
            WHERE deleted_at IS NULL
              AND ts >= DATE '2025-01-01' AND ts <= DATE '2025-03-31'
              AND entity_id IN (
                  SELECT entity_id FROM dcmj_mem1 WHERE deleted_at IS NULL AND k2 = 100 AND entity_id IS NOT NULL
                  UNION
                  SELECT m2.entity_id FROM dcmj_mem1 m1 JOIN dcmj_mem2 m2 ON m2.k1 = m1.k1 AND m2.deleted_at IS NULL
                  WHERE m1.deleted_at IS NULL AND m1.k2 = 100
              )
        )
        SELECT period,
               coalesce(m.tag, r.key) AS k1,
               count(DISTINCT f.id) AS cnt,
               round(avg((r.value #>> '{}')::float8)::numeric, 6) AS val
        FROM f
        CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
        LEFT JOIN dcmj_maps m ON m.src_id = f.src_id AND m.src_key = r.key
        GROUP BY 1, 2
        ORDER BY 1, 2
    $q$;
$$;

CREATE FUNCTION pg_temp.dcmj_parity(label text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    q text := pg_temp.dcmj_query();
    diff_cnt int;
BEGIN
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
    RETURN label || ':' || CASE WHEN diff_cnt = 0 THEN 'ok' ELSE 'diff=' || diff_cnt END;
END;
$$;

CREATE FUNCTION pg_temp.dcmj_check_warm() RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    q text := pg_temp.dcmj_query();
    plan_txt text;
    hits int;
    loaded bigint;
    opts text;
BEGIN
    opts := CASE WHEN current_setting('server_version_num')::int >= 180000
                 THEN 'ANALYZE, BUFFERS, SIFT'
                 ELSE 'ANALYZE, BUFFERS' END;
    EXECUTE 'EXPLAIN (' || opts || ') ' || q;
    SELECT string_agg(line, E'\n') INTO plan_txt
    FROM (SELECT line FROM pg_temp.dcmj_explain(opts, q) AS line) s;
    hits := COALESCE((regexp_match(plan_txt, 'Lookup Cache: ([0-9]+) hit'))[1]::int, 0);
    loaded := COALESCE((regexp_match(plan_txt, 'Lookup Work: [0-9]+ rows read, ([0-9]+) rows loaded'))[1]::bigint, 0);
    RETURN 'hits>=' || CASE WHEN hits >= 1 THEN '1' ELSE '0' END ||
           ',loaded<=10:' || CASE WHEN loaded <= 10 THEN 'ok' ELSE 'no' END;
END;
$$;

CREATE FUNCTION pg_temp.dcmj_explain(opts text, sql_text text)
RETURNS SETOF text LANGUAGE plpgsql AS $$
BEGIN
    RETURN QUERY EXECUTE 'EXPLAIN (' || opts || ') ' || sql_text;
END;
$$;

-- 1. Pre-DML parity
SELECT pg_temp.dcmj_parity('pre_dml');

-- 2. Warm repeat must hit Lookup Cache without reloading the UNION dim
SELECT pg_temp.dcmj_check_warm();

-- 3. INSERT into mem2 invalidates cached dim
INSERT INTO dcmj_mem2 (k1, entity_id, deleted_at) VALUES (1, 20001, NULL);
SELECT pg_temp.dcmj_parity('after_insert_mem2');

-- 4. UPDATE on mem2 invalidates cached dim
UPDATE dcmj_mem2 SET entity_id = 20002 WHERE k1 = 1 AND entity_id = 20001;
SELECT pg_temp.dcmj_parity('after_update_mem2');

-- 5. DELETE from mem2 invalidates cached dim
DELETE FROM dcmj_mem2 WHERE k1 = 1 AND entity_id = 20002;
SELECT pg_temp.dcmj_parity('after_delete_mem2');

DROP TABLE dcmj_maps, dcmj_mem1, dcmj_mem2, dcmj_facts;
