-- The plain plan's cost counts the rows that a materialized nested-loop semi join can pass on,
-- as it does for a hash or merge semi join; with the planner's smaller row estimate the plain
-- plan looks cheaper than it is and Sift Aggregate is refused.
SET sift.test_create_format1 = off;
\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '256MB';
SET effective_cache_size = '4GB';
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET sift.enable_col_scan = off;

SET client_min_messages = warning;
DROP TABLE IF EXISTS ents, maps, members, facts CASCADE;
RESET client_min_messages;

CREATE TABLE ents (id int PRIMARY KEY, label text NOT NULL);
CREATE TABLE maps (src_id int NOT NULL, src_key text NOT NULL, out_k1 text NOT NULL);
CREATE TABLE members (tag int NOT NULL, val int NOT NULL);
CREATE TABLE facts (
    id        int NOT NULL,
    entity_id int NOT NULL,
    src_id    int NOT NULL,
    ts        date NOT NULL,
    doc       jsonb NOT NULL,
    pad       text NOT NULL
) WITH (fillfactor = 12);

INSERT INTO ents SELECT e, 'lbl_' || (e % 5) FROM generate_series(1, 1000) AS e;
INSERT INTO maps SELECT s, k, 'cat_' || left(k, 1) FROM generate_series(1, 4) AS s, unnest(ARRAY['a_1', 'b_1']) AS k;
INSERT INTO members
SELECT CASE WHEN g <= 2000 THEN 1 ELSE 2 + g % 50 END, g FROM generate_series(1, 40000) AS g;
INSERT INTO facts
SELECT g, 1 + ((g - 1) % 1000), 1 + ((g - 1) % 4), DATE '2016-01-01' + (((g - 1) / 1000) * 3650 / 40),
       jsonb_build_object('a_1', round((5.0 + ((g * 7) % 50) / 10.0)::numeric, 1),
                          'b_1', round((5.0 + ((g * 11) % 50) / 10.0)::numeric, 1)),
       repeat('x', 280)
FROM generate_series(1, 40000) AS g;

CREATE INDEX facts_entity_id_idx ON facts (entity_id);
CREATE INDEX members_tag_idx ON members (tag);
SET client_min_messages = warning;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, src_id, ts, doc)
WITH (key_order = 'entity_id, ts', paths = 'doc.* float8', preagg = basic);
RESET client_min_messages;
VACUUM ANALYZE ents, maps, members, facts;

DO $$
DECLARE
    q text := $q$
        WITH e AS MATERIALIZED (
            SELECT id, label FROM ents
            WHERE id <= 15 AND EXISTS (SELECT 1 FROM members m WHERE m.tag = 1 AND m.val % 100 = ents.id)
        ),
        f AS NOT MATERIALIZED (
            SELECT facts.id, facts.entity_id, facts.src_id, facts.doc, 'cur'::text AS period
            FROM facts JOIN e ON e.id = facts.entity_id
            WHERE facts.ts >= DATE '2025-08-15' AND facts.ts <= DATE '2025-09-14'
            UNION ALL
            SELECT facts.id, facts.entity_id, facts.src_id, facts.doc, 'prev'::text AS period
            FROM facts JOIN e ON e.id = facts.entity_id
            WHERE facts.ts >= DATE '2024-08-15' AND facts.ts <= DATE '2024-09-14'
        )
        SELECT period, coalesce(m.out_k1, split_part(r.key, '_', 1)) AS k1,
               round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
               count(DISTINCT f.id) AS ids, count(DISTINCT f.entity_id) AS ents
        FROM f
        CROSS JOIN LATERAL jsonb_each(f.doc) AS r(key, value)
        LEFT JOIN maps m ON m.src_id = f.src_id AND m.src_key = r.key
        GROUP BY 1, 2
        ORDER BY 1, 2
    $q$;
    line    text;
    chosen  boolean := false;
    differs bigint;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    EXECUTE 'CREATE TEMP TABLE plain_rows AS ' || q;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    EXECUTE 'CREATE TEMP TABLE pushed_rows AS ' || q;
    SELECT count(*) INTO differs
    FROM ((TABLE plain_rows EXCEPT ALL TABLE pushed_rows) UNION ALL (TABLE pushed_rows EXCEPT ALL TABLE plain_rows)) d;
    FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
        chosen := chosen OR line LIKE '%Custom Scan (Sift Aggregate)%';
    END LOOP;
    RAISE NOTICE 'rows that differ: %, Sift Aggregate chosen: %', differs, chosen;
END;
$$;
DROP TABLE plain_rows, pushed_rows, ents, maps, members, facts;
DROP EXTENSION pg_sift;
