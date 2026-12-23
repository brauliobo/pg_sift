-- Scope map measures > 32 keys (SIFT_SCOPE_MEAS_CAP = 128) stay complete_map_meas = 1,
-- serve Sift Scope Summary with GranulesScanned = 0, pass sift.check(..., true), and
-- survive incremental refresh adding new keys past 48.
\pset format unaligned
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET sift.parallel_scan = off;

CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TABLE mem1 (
    ent_id int NOT NULL,
    k_id int NOT NULL,
    deleted_at timestamptz
);

INSERT INTO mem1 (ent_id, k_id, deleted_at)
SELECT g, 1 + (g % 4), NULL::timestamptz
FROM generate_series(1, 200) g;

CREATE UNIQUE INDEX mem1_active ON mem1 (k_id, ent_id) WHERE deleted_at IS NULL;

CREATE TABLE facts (
    id int NOT NULL,
    ent_id int NOT NULL,
    dt date NOT NULL,
    deleted_at timestamptz,
    c1 int NOT NULL,
    c2 double precision NOT NULL,
    doc jsonb NOT NULL
);

INSERT INTO facts (id, ent_id, dt, deleted_at, c1, c2, doc)
SELECT
    g,
    1 + (g % 200),
    DATE '2026-01-01' + (g % 90),
    NULL::timestamptz,
    1 + (g % 5),
    (5 + (g % 5))::float8,
    jsonb_build_object(
        'm',
        jsonb_build_object(
            'k' || lpad((1 + ((g / 4) % 48))::text, 2, '0'),        (4 + (g % 7))::float8,
            'k' || lpad((1 + (((g / 4) + 16) % 48))::text, 2, '0'), (5 + (g % 6))::float8,
            'k' || lpad((1 + (((g / 4) + 32) % 48))::text, 2, '0'), (6 + (g % 5))::float8
        )
    )
FROM generate_series(1, 16000) g;

VACUUM (FREEZE, ANALYZE) mem1, facts;

CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, dt, deleted_at, c1, c2, doc)
WITH (
    key_order = 'ent_id, dt',
    paths = 'doc.m.* float8',
    preagg = 'off'
)
WHERE deleted_at IS NULL;

CREATE INDEX scope_a ON facts USING sift_scope (ent_id, dt)
WITH (
    base = col_idx,
    pairs = 'mem1(ent_id, k_id) using mem1_active',
    measures = 'c1, c2, doc.m.*: [6.0, 8.0]'
)
WHERE deleted_at IS NULL;

CREATE FUNCTION check_map_48(expect_keys int) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    v_problems int;
    d1 bigint;
    d2 bigint;
    n_keys bigint;
    p_tgt jsonb;
    tgt_summary int;
    tgt_stored int;
    tgt_gran int;
BEGIN
    SELECT count(*) INTO v_problems FROM sift.check('scope_a', true);
    IF v_problems <> 0 THEN
        RAISE EXCEPTION 'sift.check reported % problem(s)', v_problems;
    END IF;

    DROP TABLE IF EXISTS _res_sift, _res_pg;
    CREATE TEMP TABLE _res_sift AS
    SELECT mv.key,
           round(avg((mv.value #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(*) FILTER (WHERE (mv.value #>> '{}')::float8 >= 8.0) AS hi_n,
           count((mv.value #>> '{}')::float8) AS val_n
    FROM facts
    CROSS JOIN LATERAL jsonb_each(facts.doc -> 'm') AS mv(key, value)
    WHERE facts.deleted_at IS NULL
      AND facts.dt >= DATE '2026-01-01' AND facts.dt < DATE '2026-03-01'
      AND facts.ent_id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND k_id = 1)
    GROUP BY mv.key
    ORDER BY mv.key;

    SET LOCAL sift.enable_agg = off;
    CREATE TEMP TABLE _res_pg AS
    SELECT mv.key,
           round(avg((mv.value #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(*) FILTER (WHERE (mv.value #>> '{}')::float8 >= 8.0) AS hi_n,
           count((mv.value #>> '{}')::float8) AS val_n
    FROM facts
    CROSS JOIN LATERAL jsonb_each(facts.doc -> 'm') AS mv(key, value)
    WHERE facts.deleted_at IS NULL
      AND facts.dt >= DATE '2026-01-01' AND facts.dt < DATE '2026-03-01'
      AND facts.ent_id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND k_id = 1)
    GROUP BY mv.key
    ORDER BY mv.key;
    RESET sift.enable_agg;

    SELECT count(*) INTO d1 FROM (SELECT * FROM _res_sift EXCEPT ALL SELECT * FROM _res_pg) t;
    SELECT count(*) INTO d2 FROM (SELECT * FROM _res_pg EXCEPT ALL SELECT * FROM _res_sift) t;
    SELECT count(*) INTO n_keys FROM _res_sift;
    DROP TABLE _res_sift, _res_pg;

    EXECUTE $q$
        EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)
        SELECT mv.key,
               avg((mv.value #>> '{}')::float8) AS avg_v,
               count(*) FILTER (WHERE (mv.value #>> '{}')::float8 >= 8.0) AS hi_n,
               count((mv.value #>> '{}')::float8) AS val_n
        FROM facts
        CROSS JOIN LATERAL jsonb_each(facts.doc -> 'm') AS mv(key, value)
        WHERE facts.deleted_at IS NULL
          AND facts.dt >= DATE '2026-01-01' AND facts.dt < DATE '2026-03-01'
          AND facts.ent_id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND k_id = 1)
        GROUP BY mv.key
        ORDER BY mv.key
    $q$ INTO p_tgt;

    WITH RECURSIVE nodes(n) AS (
        SELECT p_tgt->0->'Plan'
        UNION ALL
        SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT
        count(*) FILTER (WHERE n->>'Custom Plan Provider' = 'Sift Scope Summary'),
        COALESCE(sum((n->>'Stored Summaries Read')::int), 0),
        COALESCE(sum(COALESCE((n->'Sift'->'Granules'->>'Scanned')::int, (n->'Granules'->>'Scanned')::int, 0)), 0)
    INTO tgt_summary, tgt_stored, tgt_gran
    FROM nodes;

    RETURN format('check=%s parity=%s/%s keys=%s/%s summary=%s stored=%s gran=%s',
                  v_problems, d1, d2, n_keys, expect_keys,
                  tgt_summary >= 1, tgt_stored >= 1, tgt_gran);
END $$;

SELECT check_map_48(48) AS initial_48;

-- Incremental refresh adding 2 new map keys (k49, k50) + deleting rows
INSERT INTO facts (id, ent_id, dt, deleted_at, c1, c2, doc)
SELECT
    16000 + g,
    1 + (g % 200),
    DATE '2026-01-15' + (g % 30),
    NULL::timestamptz,
    3,
    8.5,
    jsonb_build_object('m', jsonb_build_object('k49', (6 + (g % 4))::float8, 'k50', (7 + (g % 3))::float8))
FROM generate_series(1, 400) g;

DELETE FROM facts WHERE id <= 40;
VACUUM facts;

SELECT check_map_48(50) AS after_refresh_50;

DROP FUNCTION check_map_48(int);
DROP TABLE facts, mem1;
DROP EXTENSION pg_sift;
