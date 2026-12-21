-- Multi-pass CTE planning opens one probe-once span around plan_statement so
-- plain, dimensions, cte_alternative, and lateral_share passes do not each
-- re-descend ordered btree indexes via get_actual_variable_range(), and the
-- cache is keyed by (relid, attnum) so repeated scans within the same root
-- also skip re-probing.

CREATE SCHEMA cte_probe_once_span;
SET search_path = cte_probe_once_span, public;

CREATE TABLE ents (
    id int PRIMARY KEY,
    etype text NOT NULL,
    c1 text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO ents
SELECT g, CASE WHEN g % 2 = 0 THEN 't1' ELSE 't2' END, 'r' || (1 + (g % 5))
FROM generate_series(1, 200) g;

CREATE TABLE mem_g (
    ent_id int NOT NULL,
    grp_id int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);

INSERT INTO mem_g
SELECT g, 1 + (g % 10), NULL
FROM generate_series(1, 200) g;

CREATE INDEX mem_g_active ON mem_g (grp_id, ent_id) WHERE deleted_at IS NULL;

CREATE TABLE maps (
    id serial PRIMARY KEY,
    etype text NOT NULL,
    k1 text NOT NULL,
    k2 text NOT NULL,
    mk1 text NOT NULL,
    mk2 text NOT NULL,
    scope_ids int[]
) WITH (autovacuum_enabled = false);

INSERT INTO maps (etype, k1, k2, mk1, mk2, scope_ids) VALUES
    ('t1', 'a', 'x', 'ma', 'mx', NULL),
    ('t1', 'b', 'y', 'mb', 'my', NULL),
    ('t2', 'a', 'x', 'ma', 'mx', NULL),
    ('t2', 'b', 'y', 'mb', 'my', NULL);

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    ent_id int NOT NULL,
    src_id int NOT NULL,
    d date NOT NULL,
    deleted_at timestamptz,
    doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts (id, ent_id, src_id, d, deleted_at, doc)
SELECT g::bigint,
       1 + ((g - 1) % 200),
       1 + ((g - 1) % 4),
       DATE '2025-01-01' + (((g - 1) % 365)::int),
       NULL,
       jsonb_build_object(
           'items', jsonb_build_array(
               jsonb_build_object(
                   'k1', CASE WHEN g % 2 = 0 THEN 'a' ELSE 'b' END,
                   'k2', CASE WHEN g % 2 = 0 THEN 'x' ELSE 'y' END,
                   'tag', CASE WHEN g % 3 = 0 THEN 'p' ELSE 'n' END,
                   'val', 5.0 + ((g % 5)::float8)
               )
           )
       )
FROM generate_series(1, 12000) g;

CREATE INDEX facts_ent_d_idx ON facts (ent_id, d);
CREATE INDEX facts_d_idx ON facts (d);
CREATE INDEX facts_src_d_idx ON facts (src_id, d);

CREATE INDEX facts_col ON facts USING sift_col (id, ent_id, src_id, d, deleted_at, doc)
WITH (
    key_order = 'ent_id, d',
    paths = 'doc.items[]{k1 astext, k2 astext, tag astext, val float8}'
);

CREATE INDEX scope_a ON facts USING sift_scope (ent_id, d)
WITH (
    base = facts_col,
    pairs = 'mem_g(ent_id, grp_id) using mem_g_active',
    dims = 'src_id'
) WHERE (deleted_at IS NULL);

ANALYZE ents, mem_g, maps, facts;

DO $$
DECLARE
    q text := $q$
        WITH base AS (
            SELECT f.id, f.ent_id, f.d, f.doc, e.etype, 'cur'::text AS per
            FROM facts f
            JOIN ents e ON e.id = f.ent_id
            WHERE f.deleted_at IS NULL
              AND f.d >= DATE '2025-02-01' AND f.d <= DATE '2025-05-31'
              AND f.ent_id IN (SELECT ent_id FROM mem_g WHERE deleted_at IS NULL AND grp_id = 1)
            UNION ALL
            SELECT f.id, f.ent_id, f.d, f.doc, e.etype, 'prev'::text AS per
            FROM facts f
            JOIN ents e ON e.id = f.ent_id
            WHERE f.deleted_at IS NULL
              AND f.d >= DATE '2025-06-01' AND f.d <= DATE '2025-09-30'
              AND f.ent_id IN (SELECT ent_id FROM mem_g WHERE deleted_at IS NULL AND grp_id = 1)
        ),
        u AS (
            SELECT b.id, b.ent_id, b.per, mp.mk1, mp.mk2,
                   (el->>'val')::float8 AS val
            FROM base b
            CROSS JOIN LATERAL jsonb_array_elements(b.doc->'items') el
            INNER JOIN maps mp
              ON COALESCE(mp.scope_ids, '{}'::int[]) = '{}'::int[]
             AND mp.etype = b.etype AND mp.k1 = el->>'k1' AND mp.k2 = el->>'k2'
            WHERE mp.mk1 IS NOT NULL
        )
        SELECT per, mk1, mk2, round(avg(val)::numeric, 6) AS avg_v, count(val) AS n_v FROM u GROUP BY 1, 2, 3
        UNION ALL
        SELECT per, mk1, NULL::text, round(avg(val)::numeric, 6) AS avg_v, count(val) AS n_v FROM u GROUP BY 1, 2
        UNION ALL
        SELECT per, NULL::text, NULL::text, round(avg(val)::numeric, 6) AS avg_v, count(val) AS n_v FROM u GROUP BY 1
    $q$;
    line text;
    plan_sift text := '';
    plan_pg text := '';
    sift_plan_hits int;
    pg_plan_hits int;
    diff_cnt bigint;
    -- Bound derivation: with a single probe-once span covering all planner
    -- passes and (relid, attnum) deduplication, Sift probes each ordered btree
    -- index at most once per statement, matching PG-only planning buffer hits.
    -- Allow a small slack of 4 hits for minor metadata/catalog lookups that can
    -- vary across PG versions/builds without masking a re-probe (each btree
    -- re-probe on this schema adds ~10+ hits; without the fix Sift hit 118 vs 44).
    max_slack constant int := 4;
BEGIN
    CREATE TEMP TABLE res_sift ON COMMIT DROP AS
        SELECT ''::text AS per, ''::text AS mk1, ''::text AS mk2, 0::numeric AS avg_v, 0::bigint AS n_v WHERE false;
    CREATE TEMP TABLE res_pg ON COMMIT DROP AS
        SELECT ''::text AS per, ''::text AS mk1, ''::text AS mk2, 0::numeric AS avg_v, 0::bigint AS n_v WHERE false;

    EXECUTE 'INSERT INTO res_sift ' || q;
    PERFORM set_config('sift.enable_agg', 'off', true);
    EXECUTE 'INSERT INTO res_pg ' || q;
    PERFORM set_config('sift.enable_agg', 'on', true);

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM res_sift EXCEPT ALL SELECT * FROM res_pg)
        UNION ALL
        (SELECT * FROM res_pg EXCEPT ALL SELECT * FROM res_sift)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'PARITY FAIL: % differing rows', diff_cnt;
    END IF;

    -- Warm up relcache/catcache/metadata caches for both modes.
    PERFORM set_config('sift.enable_agg', 'off', true);
    FOR line IN EXECUTE 'EXPLAIN (BUFFERS, COSTS OFF) ' || q LOOP NULL; END LOOP;
    PERFORM set_config('sift.enable_agg', 'on', true);
    FOR line IN EXECUTE 'EXPLAIN (BUFFERS, COSTS OFF) ' || q LOOP NULL; END LOOP;

    -- Measure warm steady-state Planning shared buffer hits.
    PERFORM set_config('sift.enable_agg', 'off', true);
    FOR line IN EXECUTE 'EXPLAIN (BUFFERS, COSTS OFF) ' || q LOOP
        plan_pg := plan_pg || line || E'\n';
    END LOOP;

    PERFORM set_config('sift.enable_agg', 'on', true);
    FOR line IN EXECUTE 'EXPLAIN (BUFFERS, COSTS OFF) ' || q LOOP
        plan_sift := plan_sift || line || E'\n';
    END LOOP;

    pg_plan_hits   := COALESCE((regexp_match(plan_pg,   'Planning:\n\s+Buffers: shared hit=([0-9]+)'))[1]::int, 0);
    sift_plan_hits := COALESCE((regexp_match(plan_sift, 'Planning:\n\s+Buffers: shared hit=([0-9]+)'))[1]::int, 0);

    IF pg_plan_hits <= 0 OR sift_plan_hits <= 0 THEN
        RAISE EXCEPTION 'SETUP FAIL: could not parse planning buffers (pg=%, sift=%)', pg_plan_hits, sift_plan_hits;
    END IF;

    IF sift_plan_hits > pg_plan_hits + max_slack THEN
        RAISE EXCEPTION 'warm Sift planning touched % shared buffers vs PG-only % (bound: <= %)',
            sift_plan_hits, pg_plan_hits, pg_plan_hits + max_slack;
    END IF;

    RAISE NOTICE 'probe_once ok: sift_plan_hits <= pg_plan_hits + %', max_slack;
END $$;

DROP SCHEMA cte_probe_once_span CASCADE;
