-- Regression test: scope-created ctid journals on nullable leading keys must
-- cover all rows for dim_cache: warm repeat hits Lookup Cache and DML on
-- NULL-key rows preserves parity.
SET sift.test_create_format1 = off;
\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '256MB';

CREATE TABLE dcnj_mem2 (
    k1          int NOT NULL,
    entity_id   int NOT NULL,
    deleted_at  timestamp
);

CREATE TABLE dcnj_mem1 (
    k2          int NOT NULL,
    entity_id   int,
    k1          int,
    deleted_at  timestamp
);

CREATE TABLE dcnj_maps (
    src_id  int NOT NULL,
    src_key text NOT NULL,
    tag     text NOT NULL
);

CREATE TABLE dcnj_facts (
    id          int NOT NULL,
    entity_id   int NOT NULL,
    src_id      int NOT NULL,
    ts          date NOT NULL,
    deleted_at  timestamp,
    doc         jsonb NOT NULL
);

INSERT INTO dcnj_mem2 (k1, entity_id, deleted_at)
SELECT g, ((g - 1) * 200) + e, NULL::timestamp
FROM generate_series(1, 20) AS g,
     generate_series(1, 200) AS e;

INSERT INTO dcnj_mem1 (k2, entity_id, k1, deleted_at)
SELECT 100, NULL::int, g, NULL::timestamp
FROM generate_series(1, 20) AS g
UNION ALL
SELECT 1000 + g, g, -g, NULL::timestamp
FROM generate_series(1, 500) AS g;

INSERT INTO dcnj_maps (src_id, src_key, tag)
VALUES (1, 'a', 'c1'), (1, 'b', 'c2');

INSERT INTO dcnj_facts (id, entity_id, src_id, ts, deleted_at, doc)
SELECT
    g,
    CASE WHEN g <= 1000 THEN 20001 + ((g - 1) % 20) ELSE 1 + ((g - 1) % 1000) END,
    1,
    DATE '2025-01-01' + ((g - 1) % 365),
    NULL::timestamp,
    jsonb_build_object('a', 8.0 + (g % 3), 'b', 6.0 + (g % 4))
FROM generate_series(1, 10000) AS g;

CREATE UNIQUE INDEX dcnj_mem2_k1_ent_idx ON dcnj_mem2 (k1, entity_id) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX dcnj_mem1_ent_k2_idx ON dcnj_mem1 (entity_id, k2) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX dcnj_mem1_k1_k2_idx ON dcnj_mem1 (k1, k2) WHERE deleted_at IS NULL;
CREATE INDEX dcnj_mem1_k2_idx ON dcnj_mem1 (k2) WHERE deleted_at IS NULL;

CREATE INDEX dcnj_facts_col ON dcnj_facts USING sift_col (id, entity_id, src_id, ts, deleted_at, doc)
WITH (key_order = 'entity_id, ts', paths = 'doc.* float8');

CREATE INDEX dcnj_facts_scope ON dcnj_facts USING sift_scope (entity_id, ts)
WITH (base = dcnj_facts_col,
      pairs = 'dcnj_mem1(entity_id, k2) using dcnj_mem1_ent_k2_idx | dcnj_mem1(k1, k2) using dcnj_mem1_k1_k2_idx via dcnj_mem2(k1, entity_id) using dcnj_mem2_k1_ent_idx',
      measures = 'doc.*')
WHERE deleted_at IS NULL;

VACUUM ANALYZE dcnj_mem2, dcnj_mem1, dcnj_maps, dcnj_facts;

CREATE FUNCTION pg_temp.dcnj_query() RETURNS text LANGUAGE sql AS $$
    SELECT $q$
        WITH f AS NOT MATERIALIZED (
            SELECT id, entity_id, src_id, doc, 'cur'::text AS period
            FROM dcnj_facts
            WHERE deleted_at IS NULL
              AND ts >= DATE '2025-07-01' AND ts <= DATE '2025-09-30'
              AND entity_id IN (
                  SELECT entity_id FROM dcnj_mem1 WHERE deleted_at IS NULL AND k2 = 100 AND entity_id IS NOT NULL
                  UNION
                  SELECT m2.entity_id FROM dcnj_mem1 m1 JOIN dcnj_mem2 m2 ON m2.k1 = m1.k1 AND m2.deleted_at IS NULL
                  WHERE m1.deleted_at IS NULL AND m1.k2 = 100
              )
            UNION ALL
            SELECT id, entity_id, src_id, doc, 'prev'::text AS period
            FROM dcnj_facts
            WHERE deleted_at IS NULL
              AND ts >= DATE '2025-01-01' AND ts <= DATE '2025-03-31'
              AND entity_id IN (
                  SELECT entity_id FROM dcnj_mem1 WHERE deleted_at IS NULL AND k2 = 100 AND entity_id IS NOT NULL
                  UNION
                  SELECT m2.entity_id FROM dcnj_mem1 m1 JOIN dcnj_mem2 m2 ON m2.k1 = m1.k1 AND m2.deleted_at IS NULL
                  WHERE m1.deleted_at IS NULL AND m1.k2 = 100
              )
        )
        SELECT period,
               coalesce(m.tag, r.key) AS k1,
               count(DISTINCT f.id) AS cnt,
               round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v
        FROM f
        CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
        LEFT JOIN dcnj_maps m ON m.src_id = f.src_id AND m.src_key = r.key
        GROUP BY 1, 2
        ORDER BY 1, 2
    $q$;
$$;

CREATE FUNCTION pg_temp.dcnj_cache_hit(q text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE
    line text;
BEGIN
    FOR line IN EXECUTE 'EXPLAIN (ANALYZE) ' || q LOOP
        IF line ~ 'Lookup Cache: [0-9]+ hit' THEN
            RETURN (regexp_match(line, 'Lookup Cache: ([0-9]+) hit'))[1]::int;
        END IF;
    END LOOP;
    RETURN 0;
END;
$$;

CREATE FUNCTION pg_temp.dcnj_diff(q text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE
    diff_cnt int;
BEGIN
    DROP TABLE IF EXISTS pg_temp.dcnj_off, pg_temp.dcnj_on;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE dcnj_off AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'CREATE TEMP TABLE dcnj_on AS ' || q;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM pg_temp.dcnj_off EXCEPT ALL SELECT * FROM pg_temp.dcnj_on)
        UNION ALL
        (SELECT * FROM pg_temp.dcnj_on EXCEPT ALL SELECT * FROM pg_temp.dcnj_off)
    ) d;
    RETURN diff_cnt;
END;
$$;

-- 1. Pre-DML parity and warm cache hit with nullable dcnj_mem1.entity_id and k1
SELECT pg_temp.dcnj_diff(pg_temp.dcnj_query()) AS pre_dml_diff;
SELECT pg_temp.dcnj_cache_hit(pg_temp.dcnj_query()) AS warm_build;
SELECT pg_temp.dcnj_cache_hit(pg_temp.dcnj_query()) AS warm_hits;

-- 2. INSERT a NULL-key row referencing a new mem2 group
INSERT INTO dcnj_mem1 (k2, entity_id, k1, deleted_at) VALUES (100, NULL, 99, NULL);
INSERT INTO dcnj_mem2 (k1, entity_id, deleted_at) VALUES (99, 20001, NULL);
SELECT pg_temp.dcnj_diff(pg_temp.dcnj_query()) AS post_insert_diff;

-- 3. Warm again and UPDATE the NULL-key row
SELECT pg_temp.dcnj_cache_hit(pg_temp.dcnj_query()) AS warm_after_insert;
UPDATE dcnj_mem1 SET deleted_at = now() WHERE k2 = 100 AND entity_id IS NULL AND k1 = 99;
SELECT pg_temp.dcnj_diff(pg_temp.dcnj_query()) AS post_update_diff;

-- 4. DELETE a NULL-key row
DELETE FROM dcnj_mem1 WHERE k2 = 100 AND entity_id IS NULL AND k1 = 1;
SELECT pg_temp.dcnj_diff(pg_temp.dcnj_query()) AS post_delete_diff;

DROP TABLE dcnj_facts, dcnj_maps, dcnj_mem1, dcnj_mem2;
