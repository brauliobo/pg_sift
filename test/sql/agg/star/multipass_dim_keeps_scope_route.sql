-- Multi-pass on an unrelated lookup dimension keeps the scope route of a
-- single-pass scope dimension intact.

\set QUIET on
SELECT current_setting('server_version_num')::int >= 180000 AS pg18 \gset
\if :pg18
LOAD 'pg_sift';
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET jit = off;
SET max_parallel_maintenance_workers = 0;
SET max_parallel_workers_per_gather = 0;

CREATE TEMP TABLE ents (
    id int PRIMARY KEY,
    kind text NOT NULL
);

CREATE TEMP TABLE mem1 (
    scope_id int NOT NULL,
    entity_id int NOT NULL
);

CREATE TEMP TABLE maps (
    k text NOT NULL,
    out_k1 text NOT NULL
);

CREATE TEMP TABLE facts (
    id int PRIMARY KEY,
    entity_id int NOT NULL,
    k text NOT NULL,
    ts date NOT NULL,
    val int NOT NULL
);

INSERT INTO ents
SELECT g, CASE WHEN g <= 200 OR g >= 49801 THEN 'hot' ELSE 'cold' END
FROM generate_series(1, 50000) g;

INSERT INTO mem1
SELECT (g - 1) / 200 + 1, g
FROM generate_series(1, 50000) g;
CREATE UNIQUE INDEX mem1_pairs_idx ON mem1 (scope_id, entity_id);

INSERT INTO maps
SELECT 'm' || g, 'ok' || (g % 20)
FROM generate_series(1, 60000) g; -- 60k lookup-dim rows force multi-pass on the unrelated dimension

INSERT INTO facts
SELECT
    g,
    CASE
        WHEN g <= 2000 THEN ((g - 1) % 200) + 1
        WHEN g > 98000 THEN 49801 + ((g - 98001) % 200)
        ELSE 201 + ((g - 2001) % 49600)
    END,
    'm' || (((g * 17) % 60000) + 1),
    CASE
        WHEN g <= 2000 THEN DATE '2025-01-01'
        WHEN g > 98000 THEN DATE '2025-04-10'
        ELSE DATE '2025-01-02' + ((g - 2001) % 97)
    END,
    g % 100
FROM generate_series(1, 100000) g; -- 100k fact rows span multiple granules so scope-route retention is observable

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, k, ts, val)
    WITH (key_order = 'ts, entity_id');
CREATE INDEX facts_scope ON facts USING sift_scope (entity_id, ts)
    WITH (base = facts_col, pairs = 'mem1(entity_id, scope_id) using mem1_pairs_idx');

ANALYZE ents;
ANALYZE mem1;
ANALYZE maps;
ANALYZE facts;

DO $$
DECLARE
    q text := $q$
        SELECT m.out_k1, count(*) AS c, sum(f.val) AS s
        FROM facts f
        JOIN ents e ON e.id = f.entity_id
        JOIN maps m ON m.k = f.k
        WHERE e.kind = 'hot'
          AND m.k >= 'm' AND m.out_k1 >= 'o' AND length(m.k) > 0
        GROUP BY m.out_k1
    $q$;
    p_hi text := '';
    p_lo text := '';
    passes_lo int;
    diff_cnt int;
    rec record;
BEGIN
    SET LOCAL work_mem = '64MB';
    SET LOCAL sift.enable_agg = off;
    SET LOCAL sift.enable_scan = off;
    SET LOCAL sift.enable_col_scan = off;
    EXECUTE 'CREATE TEMP TABLE ref_res ON COMMIT DROP AS ' || q;

    SET LOCAL work_mem = '2MB';
    SET LOCAL enable_nestloop = off;
    SET LOCAL enable_hashjoin = off;
    SET LOCAL enable_mergejoin = off;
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
        RAISE EXCEPTION 'parity mismatch: diff=%', diff_cnt;
    END IF;

    SET LOCAL work_mem = '64MB';
    FOR rec IN EXECUTE 'EXPLAIN (ANALYZE) ' || q LOOP
        p_hi := p_hi || rec."QUERY PLAN" || E'\n';
    END LOOP;

    SET LOCAL work_mem = '2MB';
    FOR rec IN EXECUTE 'EXPLAIN (ANALYZE) ' || q LOOP
        p_lo := p_lo || rec."QUERY PLAN" || E'\n';
    END LOOP;

    passes_lo := COALESCE((regexp_match(p_lo, 'Lookup Passes:\s*([0-9]+)'))[1]::int, 1);
    IF passes_lo < 2 THEN
        RAISE EXCEPTION 'setup failed: expected multi-pass, got %', passes_lo;
    END IF;
    IF p_hi ~ 'Scope Route:' AND p_lo !~ 'Scope Route:' THEN
        RAISE EXCEPTION 'scope route lost during multi-pass on unrelated dim:%', E'\n' || p_lo;
    END IF;
    RAISE NOTICE 'ok: scope route preserved across % passes', passes_lo;
END $$;
DROP TABLE facts, maps, mem1, ents;
DROP EXTENSION pg_sift;
\endif
\set QUIET off
SELECT 'ok' AS status;
