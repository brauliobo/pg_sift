-- Regress test: finding 07 - Sift Aggregate dim chaining must not override
-- PostgreSQL's cheaper Hash Join with a synthetic Nested Loop probing mem2.
-- Neutral names only.

SET client_min_messages = warning;
SET work_mem = '256MB';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE mem2 (
    id serial PRIMARY KEY,
    k1 int NOT NULL,
    entity_id int NOT NULL,
    deleted_at timestamp
);
INSERT INTO mem2 (k1, entity_id, deleted_at)
SELECT g, ((g * 97 + i) % 20000) + 1, NULL
FROM generate_series(1, 12) g, generate_series(1, 8000) i;
DELETE FROM mem2 a USING mem2 b WHERE a.id > b.id AND a.k1 = b.k1 AND a.entity_id = b.entity_id;

CREATE UNIQUE INDEX mem2_active_pairs ON mem2 (k1, entity_id) WHERE deleted_at IS NULL;
CREATE INDEX mem2_active_entity_idx ON mem2 (entity_id, k1) WHERE deleted_at IS NULL;

CREATE TABLE mem1 (
    id serial PRIMARY KEY,
    k2 int NOT NULL,
    entity_id int NOT NULL,
    deleted_at timestamp
);
INSERT INTO mem1 (k2, entity_id, deleted_at)
SELECT 100, i, NULL FROM generate_series(1, 1500) i;
CREATE INDEX mem1_k2_idx ON mem1 (k2, entity_id) WHERE deleted_at IS NULL;

CREATE TABLE facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamp,
    val float8 NOT NULL
);
INSERT INTO facts (id, entity_id, ts, deleted_at, val)
SELECT i,
       1 + ((i - 1) % 10000),
       date '2026-08-01' + (i % 28),
       NULL,
       ((i % 10) + 1)::float8
FROM generate_series(1, 30000) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, ts, deleted_at, val)
    WITH (key_order = 'entity_id, ts', preagg = off);

VACUUM ANALYZE mem2, mem1, facts;

DO $$
DECLARE
    q_standalone text := $q$
        SELECT gp.entity_id, gp.k1
        FROM mem2 gp
        WHERE gp.deleted_at IS NULL AND gp.k1 IN (1, 2, 3, 4)
          AND gp.entity_id IN (
              SELECT entity_id FROM mem1 WHERE deleted_at IS NULL AND k2 = 100
              UNION
              SELECT entity_id FROM mem1 WHERE deleted_at IS NULL AND k2 = 101
          )
    $q$;
    q_agg text := $q$
        SELECT gp.k1, count(f.id) AS cnt, round(avg(f.val)::numeric, 6) AS av
        FROM facts f
        INNER JOIN mem2 gp ON gp.entity_id = f.entity_id AND gp.deleted_at IS NULL
        WHERE f.deleted_at IS NULL
          AND f.ts >= date '2026-08-01' AND f.ts <= date '2026-08-31'
          AND gp.k1 IN (1, 2, 3, 4)
          AND f.entity_id IN (
              SELECT entity_id FROM mem1 WHERE deleted_at IS NULL AND k2 = 100
              UNION
              SELECT entity_id FROM mem1 WHERE deleted_at IS NULL AND k2 = 101
          )
        GROUP BY gp.k1
        ORDER BY gp.k1
    $q$;
    line text;
    standalone_plan text := '';
    sift_plan text := '';
    nl_loops bigint;
BEGIN
    FOR line IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF) ' || q_standalone LOOP
        standalone_plan := standalone_plan || line || E'\n';
    END LOOP;
    IF position('Hash Join' IN standalone_plan) = 0 AND position('Hash Semi Join' IN standalone_plan) = 0 THEN
        RAISE EXCEPTION 'PRECONDITION FAIL: standalone PG join did not choose Hash Join:%', E'\n' || standalone_plan;
    END IF;

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    DROP TABLE IF EXISTS _ref_rows;
    EXECUTE format('CREATE TEMP TABLE _ref_rows AS SELECT to_jsonb(t) AS r FROM (%s) t', q_agg);

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    FOR line IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF) ' || q_agg LOOP
        sift_plan := sift_plan || line || E'\n';
    END LOOP;
    DROP TABLE IF EXISTS _sift_rows;
    EXECUTE format('CREATE TEMP TABLE _sift_rows AS SELECT to_jsonb(t) AS r FROM (%s) t', q_agg);

    IF EXISTS (
        SELECT 1 FROM (
            (SELECT r FROM _ref_rows EXCEPT ALL SELECT r FROM _sift_rows)
            UNION ALL
            (SELECT r FROM _sift_rows EXCEPT ALL SELECT r FROM _ref_rows)
        ) diff
    ) THEN
        RAISE EXCEPTION 'PARITY MISMATCH';
    END IF;

    IF position('Custom Scan (Sift Aggregate)' IN sift_plan) = 0 THEN
        RAISE EXCEPTION 'PRECONDITION FAIL: query did not choose Custom Scan (Sift Aggregate):%', E'\n' || sift_plan;
    END IF;

    nl_loops := coalesce(
        (regexp_match(sift_plan, 'Index(?: Only)? Scan using mem2_active_entity_idx on mem2 gp[^\n]*loops=(\d+)'))[1]::bigint,
        0
    );
    IF nl_loops > 1000 THEN
        RAISE EXCEPTION 'Sift Aggregate dim chaining chose Nested Loop probing mem2_active_entity_idx % times instead of Hash Join!%',
            nl_loops, E'\n' || sift_plan;
    END IF;
END $$;

DROP INDEX facts_col, mem1_k2_idx, mem2_active_entity_idx, mem2_active_pairs;
DROP TABLE facts, mem1, mem2;
