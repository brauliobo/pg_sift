-- Scope summary map_each + deferred lookup count(DISTINCT id) with runtime
-- injectivity guard, plus nested JSONB map paths (doc->'m', doc->'a'->'b',
-- doc #> '{a,b}').
\pset format unaligned
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';

CREATE TABLE smd_mem (
    scope_id int NOT NULL,
    ent_id int NOT NULL,
    deleted_at timestamptz
);
CREATE UNIQUE INDEX smd_mem_active ON smd_mem (scope_id, ent_id) WHERE deleted_at IS NULL;

CREATE TABLE smd_maps (
    c1 int NOT NULL,
    map_k text NOT NULL,
    grp text NOT NULL,
    PRIMARY KEY (c1, map_k)
);

CREATE TABLE smd_facts (
    id bigint PRIMARY KEY,
    ent_id int NOT NULL,
    dt date NOT NULL,
    c1 int NOT NULL,
    m jsonb NOT NULL,
    doc jsonb NOT NULL,
    deleted_at timestamptz
);

INSERT INTO smd_mem SELECT 1, g, NULL FROM generate_series(1, 40) g;
INSERT INTO smd_mem SELECT 2, g, NULL FROM generate_series(41, 80) g;

INSERT INTO smd_maps VALUES
    (0, 'k1', 'g1'), (0, 'k2', 'g2'), (0, 'k3', 'g3'), (0, 'k4', 'g4'),
    (1, 'k1', 'g1'), (1, 'k2', 'g2'), (1, 'k3', 'g3'), (1, 'k4', 'g4');

INSERT INTO smd_facts
SELECT
    g,
    1 + ((g - 1) % 80),
    DATE '2025-01-01' + ((g - 1) % 60),
    (g % 2),
    jsonb_build_object(
        'k1', ((g % 10) + 1)::float8,
        'k2', (((g + 3) % 10) + 1)::float8,
        'k3', (((g + 5) % 10) + 1)::float8,
        'k4', (((g + 7) % 10) + 1)::float8
    ),
    jsonb_build_object(
        'm', jsonb_build_object(
            'k1', ((g % 10) + 1)::float8,
            'k2', (((g + 3) % 10) + 1)::float8,
            'k3', (((g + 5) % 10) + 1)::float8
        ),
        'a', jsonb_build_object(
            'b', jsonb_build_object(
                'p1', ((g % 9) + 1)::float8,
                'p2', (((g + 4) % 9) + 1)::float8
            )
        )
    ),
    NULL
FROM generate_series(1, 4800) g;

VACUUM (FREEZE, ANALYZE) smd_mem, smd_maps, smd_facts;

CREATE INDEX smd_mem_log ON smd_mem USING sift_col (ent_id, scope_id) WITH (track_changes = 'ctid');
CREATE INDEX smd_col ON smd_facts USING sift_col (id, ent_id, dt, c1, m, doc, deleted_at)
    WITH (key_order = 'dt, ent_id', paths = 'm.* float8, doc.m.* float8, doc.a.b.* float8', preagg = 'off')
    WHERE deleted_at IS NULL;
CREATE INDEX smd_scope ON smd_facts USING sift_scope (ent_id, dt)
    WITH (base = smd_col, pairs = 'smd_mem(ent_id, scope_id) using smd_mem_active',
          dims = 'c1', measures = 'm.*: [6.0, 8.0], doc.m.*: [6.0, 8.0], doc.a.b.*: [6.0, 8.0]')
    WHERE deleted_at IS NULL;

CREATE FUNCTION smd_check(q text, expect_stored boolean) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    p jsonb;
    n jsonb;
    d int;
    stored int;
    raw int;
BEGIN
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE smd_want AS ' || q;

    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON) CREATE TEMP TABLE smd_got AS ' || q INTO p;

    SELECT count(*) INTO d FROM (
        (TABLE smd_want EXCEPT ALL TABLE smd_got)
        UNION ALL
        (TABLE smd_got EXCEPT ALL TABLE smd_want)
    ) delta;
    n := p #> '{0,Plan}';
    stored := coalesce((SELECT sum(x::int) FROM jsonb_path_query(n, 'strict $.** ? (@."Actual Loops" > 0)."Stored Summaries Read"') x), 0);
    raw := coalesce((SELECT sum(x::int) FROM jsonb_path_query(n, 'strict $.** ? (@."Actual Loops" > 0)."Sift"."Granules"."Scanned"') x), 0);
    DROP TABLE smd_want, smd_got;

    IF d <> 0 THEN
        RETURN format('DIFF=%s', d);
    END IF;
    IF expect_stored AND (stored = 0 OR raw > 0) THEN
        RETURN format('NO_STORED stored=%s raw=%s', stored, raw);
    END IF;
    IF NOT expect_stored AND stored > 0 THEN
        RETURN format('UNEXPECTED_STORED stored=%s', stored);
    END IF;
    RETURN 'ok';
END $$;

-- 1. Injective COALESCE(maps.grp, r.key) with count(DISTINCT id) + filtered count(DISTINCT id)
SELECT smd_check($q$
    SELECT COALESCE(maps.grp, r.key) AS grp,
           round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS d_id,
           count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS hi_cnt
    FROM smd_facts f
    CROSS JOIN LATERAL jsonb_each(f.m) AS r(key, value)
    LEFT JOIN smd_maps maps ON maps.c1 = f.c1 AND maps.map_k = r.key
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-01-01' AND f.dt < DATE '2025-03-01'
      AND f.ent_id IN (SELECT ent_id FROM smd_mem WHERE deleted_at IS NULL AND scope_id = 1)
    GROUP BY COALESCE(maps.grp, r.key)
$q$, true) AS injective_distinct;

-- 2. Nested JSONB map paths: doc->'m', doc->'a'->'b', and doc #> '{a,b}'
SELECT smd_check($q$
    SELECT r.key,
           round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(*) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS hi_cnt
    FROM smd_facts f
    CROSS JOIN LATERAL jsonb_each(f.doc -> 'm') AS r(key, value)
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-01-01' AND f.dt < DATE '2025-03-01'
      AND f.ent_id IN (SELECT ent_id FROM smd_mem WHERE deleted_at IS NULL AND scope_id = 1)
    GROUP BY r.key
$q$, true) AS nested_doc_m;

SELECT smd_check($q$
    SELECT r.key,
           round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(*) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS hi_cnt
    FROM smd_facts f
    CROSS JOIN LATERAL jsonb_each(f.doc -> 'a' -> 'b') AS r(key, value)
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-01-01' AND f.dt < DATE '2025-03-01'
      AND f.ent_id IN (SELECT ent_id FROM smd_mem WHERE deleted_at IS NULL AND scope_id = 1)
    GROUP BY r.key
$q$, true) AS nested_doc_a_b_arrow;

SELECT smd_check($q$
    SELECT r.key,
           round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(*) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS hi_cnt
    FROM smd_facts f
    CROSS JOIN LATERAL jsonb_each(f.doc #> '{a,b}') AS r(key, value)
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-01-01' AND f.dt < DATE '2025-03-01'
      AND f.ent_id IN (SELECT ent_id FROM smd_mem WHERE deleted_at IS NULL AND scope_id = 1)
    GROUP BY r.key
$q$, true) AS nested_doc_a_b_hash;

-- 3. Colliding maps.grp (two map keys -> same grp): runtime fallback, 0/0 parity
UPDATE smd_maps SET grp = 'g1' WHERE c1 = 0 AND map_k = 'k2';
SELECT smd_check($q$
    SELECT COALESCE(maps.grp, r.key) AS grp,
           round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS d_id,
           count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS hi_cnt
    FROM smd_facts f
    CROSS JOIN LATERAL jsonb_each(f.m) AS r(key, value)
    LEFT JOIN smd_maps maps ON maps.c1 = f.c1 AND maps.map_k = r.key
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-01-01' AND f.dt < DATE '2025-03-01'
      AND f.ent_id IN (SELECT ent_id FROM smd_mem WHERE deleted_at IS NULL AND scope_id = 1)
    GROUP BY COALESCE(maps.grp, r.key)
$q$, false) AS colliding_mapped;

-- 4. Mapped key colliding with unmapped fallback r.key: runtime fallback, 0/0 parity
DELETE FROM smd_maps WHERE c1 = 0 AND map_k = 'k2';
UPDATE smd_maps SET grp = 'k2' WHERE c1 = 0 AND map_k = 'k1';
SELECT smd_check($q$
    SELECT COALESCE(maps.grp, r.key) AS grp,
           round(avg((r.value #>> '{}')::float8)::numeric, 6) AS avg_v,
           count(DISTINCT f.id) AS d_id,
           count(DISTINCT f.id) FILTER (WHERE (r.value #>> '{}')::float8 >= 8.0) AS hi_cnt
    FROM smd_facts f
    CROSS JOIN LATERAL jsonb_each(f.m) AS r(key, value)
    LEFT JOIN smd_maps maps ON maps.c1 = f.c1 AND maps.map_k = r.key
    WHERE f.deleted_at IS NULL
      AND f.dt >= DATE '2025-01-01' AND f.dt < DATE '2025-03-01'
      AND f.ent_id IN (SELECT ent_id FROM smd_mem WHERE deleted_at IS NULL AND scope_id = 1)
    GROUP BY COALESCE(maps.grp, r.key)
$q$, false) AS colliding_fallback;

DROP FUNCTION smd_check(text, boolean);
DROP TABLE smd_facts, smd_maps, smd_mem;
DROP EXTENSION pg_sift;
