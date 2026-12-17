-- Parallel cost gate: at default PostgreSQL parallel settings, small/fast scans
-- with post-join expressions (jexpr) or generic keys (genkey) must stay serial
-- instead of launching Gather/DSM workers, while still planning Gather when
-- parallel_setup_cost = 0, with exact parity against stock PostgreSQL.
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers = 8;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 1000;
SET parallel_tuple_cost = 0.1;

CREATE TABLE cg_dim (k int PRIMARY KEY, cat text NOT NULL);
INSERT INTO cg_dim SELECT i, 'c' || (i % 12) FROM generate_series(1, 500) i;

CREATE TABLE cg_facts (id int NOT NULL, grp int NOT NULL, items jsonb NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO cg_facts
SELECT i, i % 50,
       jsonb_build_array(
           jsonb_build_object('k', 1 + (i % 500), 'v', i % 10),
           jsonb_build_object('k', 1 + ((i * 7) % 500), 'v', (i + 3) % 10)
       )
FROM generate_series(1, 32000) i;
CREATE INDEX cg_facts_col ON cg_facts USING sift_col (id, grp, items)
    WITH (paths = 'items[]{k int4, v int4}');

VACUUM (FREEZE, ANALYZE) cg_dim, cg_facts;

CREATE FUNCTION pg_temp.check_plan(label text, q text, setup_cost float8)
RETURNS TABLE(tag text, pushed boolean, workers_planned int, parity boolean)
LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
    got text;
    want text;
BEGIN
    PERFORM set_config('parallel_setup_cost', setup_cost::text, true);
    EXECUTE 'EXPLAIN (COSTS OFF, FORMAT JSON) ' || q INTO j;
    pushed := jsonb_path_exists(j->0->'Plan', 'strict $.** ? (@."Custom Plan Provider" starts with "Sift")');
    workers_planned := coalesce((jsonb_path_query_first(j->0->'Plan', 'strict $.**."Workers Planned"'))::int, 0);
    EXECUTE format('SELECT string_agg(r::text, ''|'' ORDER BY r::text) FROM (%s) r', q) INTO got;
    SET LOCAL sift.enable_agg = off;
    SET LOCAL max_parallel_workers_per_gather = 0;
    EXECUTE format('SELECT string_agg(r::text, ''|'' ORDER BY r::text) FROM (%s) r', q) INTO want;
    tag := label;
    parity := got IS NOT DISTINCT FROM want;
    RETURN NEXT;
END $$;

-- 1. Unnest + dim join + post-join expression (jexpr): serial at default setup cost, parallel when setup_cost = 0
SELECT * FROM pg_temp.check_plan(
    'jexpr_default',
    'SELECT d.cat, count(*), sum(e.v + 1) FROM cg_facts f CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS e(k int, v int) JOIN cg_dim d ON d.k = e.k GROUP BY d.cat',
    1000
);
SELECT * FROM pg_temp.check_plan(
    'jexpr_free',
    'SELECT d.cat, count(*), sum(e.v + 1) FROM cg_facts f CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS e(k int, v int) JOIN cg_dim d ON d.k = e.k GROUP BY d.cat',
    0
);

-- 2. Generic key (numeric): serial at default setup cost, parallel when setup_cost = 0
SELECT * FROM pg_temp.check_plan(
    'genkey_default',
    'SELECT grp::numeric, count(*) FROM cg_facts GROUP BY 1',
    1000
);
SELECT * FROM pg_temp.check_plan(
    'genkey_free',
    'SELECT grp::numeric, count(*) FROM cg_facts GROUP BY 1',
    0
);

DROP TABLE cg_facts, cg_dim;
DROP EXTENSION pg_sift;
