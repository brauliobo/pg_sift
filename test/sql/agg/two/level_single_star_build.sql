-- Two-Level Aggregate builds and spills a star dimension at most once on
-- single-arm non-stored queries under low work_mem, transfers ownership to the
-- fallback inner scan instead of rebuilding, and reports Lookup Passes in EXPLAIN.

CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;

CREATE TEMP TABLE facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    tag text NOT NULL,
    ts date NOT NULL,
    doc jsonb NOT NULL
);

CREATE TEMP TABLE mem1 (
    scope_id int NOT NULL,
    entity_id int NOT NULL,
    tag text NOT NULL
);

INSERT INTO facts
SELECT
    g,
    (g % 500) + 1,
    't' || lpad(((g % 500) + 1)::text, 5, '0'),
    DATE '2025-01-01' + (g % 60),
    jsonb_build_object(
        'items',
        jsonb_build_array(
            jsonb_build_object('k1', 'a', 'tag', 'p', 'val', (g % 10)::double precision),
            jsonb_build_object('k1', 'b', 'tag', 'q', 'val', ((g + 3) % 10)::double precision)
        )
    )
FROM generate_series(1, 1000) g;

INSERT INTO mem1
SELECT 1, g, 't' || lpad(g::text, 5, '0')
FROM generate_series(1, 60000) g; -- 60k rows exceed low work_mem so the star dimension spills and transfers ownership once

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, tag, ts, doc)
    WITH (paths = 'doc.items[]{k1 astext, tag astext, val float8}', preagg = basic);
ANALYZE facts;
ANALYZE mem1;

DO $$
DECLARE
    q_inner text := $q$
        SELECT f.id, f.entity_id,
               'p1'::text AS band,
               avg(it.val) AS avg_val,
               count(f.id) FILTER (WHERE it.tag = 'p') AS p_cnt,
               count(f.id) AS total_cnt
        FROM facts f
        INNER JOIN LATERAL (
            SELECT tag, val
            FROM jsonb_to_recordset(f.doc['items']) AS items(k1 text, tag text, val double precision)
            WHERE val IS NOT NULL
        ) it ON true
        WHERE f.ts >= DATE '2025-01-01' AND f.ts <= DATE '2025-02-28'
          AND f.tag IN (
              SELECT m.tag FROM mem1 m
              WHERE m.scope_id = 1
          )
        GROUP BY f.id, f.entity_id
    $q$;
    q_two text;
    plan_inner text := '';
    plan_two text := '';
    inner_temp_w int;
    two_temp_w int;
    inner_passes int;
    two_passes int;
    diff_cnt int;
    rec record;
BEGIN
    q_two := $q$
        WITH inner_agg AS ($q$ || q_inner || $q$),
             bands AS (SELECT * FROM (VALUES ('p1'), ('p2')) AS b(band))
        SELECT b.band,
               avg(ia.avg_val) AS v,
               sum(ia.p_cnt)::bigint AS p_sum,
               sum(ia.total_cnt)::bigint AS tot_sum,
               count(DISTINCT ia.id) AS n_facts,
               count(DISTINCT ia.entity_id) AS n_ents
        FROM bands b
        LEFT JOIN inner_agg ia ON b.band = ia.band
        GROUP BY b.band
    $q$;

    SET LOCAL work_mem = '1MB';

    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE ref_res ON COMMIT DROP AS ' || q_two;

    SET LOCAL enable_nestloop = off;
    SET LOCAL enable_indexscan = off;
    SET LOCAL enable_hashjoin = off;
    SET LOCAL enable_mergejoin = off;
    SET LOCAL sift.enable_agg = on;
    SET LOCAL sift.enable_scan = on;
    SET LOCAL sift.enable_col_scan = on;
    EXECUTE 'CREATE TEMP TABLE sift_res ON COMMIT DROP AS ' || q_two;

    SELECT count(*) INTO diff_cnt FROM (
        (SELECT to_jsonb(t1)::text FROM ref_res t1 EXCEPT ALL SELECT to_jsonb(t2)::text FROM sift_res t2)
        UNION ALL
        (SELECT to_jsonb(t2)::text FROM sift_res t2 EXCEPT ALL SELECT to_jsonb(t1)::text FROM ref_res t1)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity mismatch (diff=%)', diff_cnt;
    END IF;

    FOR rec IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, VERBOSE) ' || q_inner LOOP
        plan_inner := plan_inner || rec."QUERY PLAN" || E'\n';
    END LOOP;

    FOR rec IN EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, VERBOSE) ' || q_two LOOP
        plan_two := plan_two || rec."QUERY PLAN" || E'\n';
    END LOOP;

    IF plan_two !~ 'Custom Scan \(Sift Two-Level Aggregate\)' THEN
        RAISE EXCEPTION 'expected Sift Two-Level Aggregate, got:%', E'\n' || plan_two;
    END IF;

    inner_passes := COALESCE((regexp_match(plan_inner, 'Lookup Passes:\s*([0-9]+)'))[1]::int, 1);
    two_passes   := COALESCE((regexp_match(plan_two,   'Lookup Passes:\s*([0-9]+)'))[1]::int, 1);
    inner_temp_w := COALESCE((regexp_match(plan_inner, 'temp read=[0-9]+ written=([0-9]+)'))[1]::int, 0);
    two_temp_w   := COALESCE((regexp_match(plan_two,   'temp read=[0-9]+ written=([0-9]+)'))[1]::int, 0);

    IF inner_passes < 2 OR inner_temp_w = 0 THEN
        RAISE EXCEPTION 'inner arm did not spill (passes=%, temp_w=%)', inner_passes, inner_temp_w;
    END IF;

    IF two_temp_w <> inner_temp_w THEN
        RAISE EXCEPTION 'expected 1x temp written (two=%, inner=%)', two_temp_w, inner_temp_w;
    END IF;

    IF two_passes <> inner_passes THEN
        RAISE EXCEPTION 'expected Lookup Passes=% in two-level EXPLAIN, got %', inner_passes, two_passes;
    END IF;

    RAISE NOTICE 'single star build ok';
END $$;

DROP TABLE facts, mem1 CASCADE;
DROP EXTENSION pg_sift;
