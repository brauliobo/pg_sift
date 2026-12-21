-- Parallel Sift Aggregate over LATERAL jsonb_each allows non-dim-preserving
-- star-join dimensions (SEMI_EQUI, ANTI_EQUI, RANGE_SMALL), launching workers
-- and matching serial execution exactly.

LOAD 'pg_sift';
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET jit = off;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE ents (
    id int PRIMARY KEY,
    kind text NOT NULL
);

CREATE TABLE mem1 (
    scope_id int NOT NULL,
    entity_id int NOT NULL
);

CREATE TABLE facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    doc jsonb NOT NULL
);

INSERT INTO ents
SELECT g, CASE WHEN g <= 500 THEN 'a' ELSE 'b' END
FROM generate_series(1, 1000) g;

-- Non-unique membership relation so PostgreSQL keeps JOIN_SEMI / JOIN_ANTI
INSERT INTO mem1
SELECT 1, (g % 500) + 1
FROM generate_series(1, 1000) g;

INSERT INTO facts
SELECT
    g,
    (g % 1000) + 1,
    DATE '2025-01-01' + (g % 180),
    jsonb_build_object(
        'm',
        jsonb_build_object(
            'k1', (g % 10)::double precision,
            'k2', ((g + 3) % 10)::double precision,
            'k3', ((g + 7) % 10)::double precision
        )
    )
FROM generate_series(1, 80000) g; -- 80k rows cross the parallel launch threshold for LATERAL jsonb_each star-join dims

SET client_min_messages = warning;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, doc)
    WITH (paths = 'doc.m.* float8');
RESET client_min_messages;
ANALYZE ents;
ANALYZE mem1;
ANALYZE facts;

DO $$
DECLARE
    queries text[][] := ARRAY[
        ARRAY['inner', $q$
            SELECT r.key, avg((r.value #>> '{}')::double precision) AS v, count(DISTINCT f.id) AS n
            FROM facts f
            CROSS JOIN LATERAL jsonb_each(f.doc['m']) AS r(key, value)
            INNER JOIN ents e ON e.id = f.entity_id
            WHERE e.kind = 'a'
            GROUP BY r.key
        $q$],
        ARRAY['semi', $q$
            SELECT r.key, avg((r.value #>> '{}')::double precision) AS v, count(DISTINCT f.id) AS n
            FROM facts f
            CROSS JOIN LATERAL jsonb_each(f.doc['m']) AS r(key, value)
            WHERE EXISTS (SELECT 1 FROM mem1 m WHERE m.scope_id = 1 AND m.entity_id = f.entity_id)
            GROUP BY r.key
        $q$],
        ARRAY['anti', $q$
            SELECT r.key, avg((r.value #>> '{}')::double precision) AS v, count(DISTINCT f.id) AS n
            FROM facts f
            CROSS JOIN LATERAL jsonb_each(f.doc['m']) AS r(key, value)
            WHERE NOT EXISTS (SELECT 1 FROM mem1 m WHERE m.scope_id = 1 AND m.entity_id = f.entity_id)
            GROUP BY r.key
        $q$],
        ARRAY['range', $q$
            WITH bands(band, rng) AS (
                VALUES ('p1', daterange('2025-01-01', '2025-03-31', '[]')),
                       ('p2', daterange('2025-04-01', '2025-06-30', '[]'))
            )
            SELECT b.band, r.key, avg((r.value #>> '{}')::double precision) AS v, count(DISTINCT f.id) AS n
            FROM facts f
            CROSS JOIN LATERAL jsonb_each(f.doc['m']) AS r(key, value)
            INNER JOIN bands b ON f.ts <@ b.rng
            GROUP BY b.band, r.key
        $q$]
    ];
    i int;
    label text;
    q text;
    plan text;
    launched int;
    diff_cnt int;
    rec record;
BEGIN
    SET LOCAL work_mem = '64MB';
    SET LOCAL max_parallel_workers_per_gather = 4;
    SET LOCAL parallel_setup_cost = 0;
    SET LOCAL parallel_tuple_cost = 0;
    SET LOCAL min_parallel_table_scan_size = 0;
    SET LOCAL min_parallel_index_scan_size = 0;
    SET LOCAL enable_nestloop = off;

    FOR i IN 1 .. array_length(queries, 1) LOOP
        label := queries[i][1];
        q := queries[i][2];

        SET LOCAL sift.enable_agg = off;
        SET LOCAL sift.enable_scan = off;
        SET LOCAL sift.enable_col_scan = off;
        EXECUTE 'CREATE TEMP TABLE ref_res ON COMMIT DROP AS ' || q;

        SET LOCAL sift.enable_agg = on;
        SET LOCAL sift.enable_scan = on;
        SET LOCAL sift.enable_col_scan = on;
        EXECUTE 'CREATE TEMP TABLE sift_res ON COMMIT DROP AS ' || q;

        SELECT count(*) INTO diff_cnt FROM (
            (SELECT to_jsonb(t1)::text FROM ref_res t1 EXCEPT ALL SELECT to_jsonb(t2)::text FROM sift_res t2)
            UNION ALL
            (SELECT to_jsonb(t2)::text FROM sift_res t2 EXCEPT ALL SELECT to_jsonb(t1)::text FROM ref_res t1)
        ) d;
        IF diff_cnt <> 0 THEN
            RAISE EXCEPTION '[%] parity mismatch (diff=%)', label, diff_cnt;
        END IF;
        DROP TABLE ref_res, sift_res;

        plan := '';
        FOR rec IN EXECUTE 'EXPLAIN (ANALYZE, VERBOSE) ' || q LOOP
            plan := plan || rec."QUERY PLAN" || E'\n';
        END LOOP;

        launched := COALESCE((regexp_match(plan, 'Workers Launched:\s*([0-9]+)'))[1]::int, 0);
        IF launched < 1 THEN
            RAISE EXCEPTION '[%] expected Workers Launched >= 1, got %:%', label, launched, E'\n' || plan;
        END IF;

        RAISE NOTICE '%: ok (workers launched >= 1)', label;
    END LOOP;
END $$;

DROP TABLE facts, ents, mem1 CASCADE;
DROP EXTENSION pg_sift;
