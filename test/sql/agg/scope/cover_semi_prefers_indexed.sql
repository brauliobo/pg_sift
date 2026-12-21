-- cover_semi() must fold an unindexed semi-join even when it is narrower
-- than a semi-join backed by a sift_scope pairs index, so the indexed scope
-- keeps serving from its stored summary.
\pset format unaligned
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.async_maintenance = off;
SET sift.parallel_scan = off;
SET work_mem = '64MB';
SET TimeZone = 'UTC';

CREATE TABLE ents (
    id int PRIMARY KEY,
    tag text NOT NULL
) WITH (autovacuum_enabled = false);
CREATE TABLE mem1 (
    ent_id int NOT NULL,
    g_id int NOT NULL,
    deleted_at timestamptz
) WITH (autovacuum_enabled = false);
CREATE TABLE facts (
    id int PRIMARY KEY,
    ent_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    val double precision NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO ents
SELECT i, CASE WHEN i <= 40 THEN 't1' ELSE 't2' END
FROM generate_series(1, 200) i;

INSERT INTO mem1(g_id, ent_id)
SELECT 1, i FROM generate_series(1, 150) i;

INSERT INTO facts
SELECT i, ((i - 1) % 200) + 1, date '2026-08-01' + ((i % 60)::int), NULL,
       5.0 + (i % 5)
FROM generate_series(1, 20000) i;

CREATE INDEX mem1_g_ent ON mem1(g_id, ent_id) WHERE deleted_at IS NULL;
CREATE INDEX mem1_j ON mem1 USING sift_col (ent_id, g_id) WITH (track_changes = ctid) WHERE deleted_at IS NULL;
CREATE INDEX facts_col ON facts USING sift_col (ent_id, ts, id, deleted_at, val) WITH (track_changes = id);
CREATE INDEX facts_scope ON facts USING sift_scope (ent_id, ts)
    WITH (base = facts_col, pairs = 'mem1(ent_id, g_id) using mem1_g_ent')
    WHERE deleted_at IS NULL;

VACUUM ANALYZE ents, mem1, facts;
SELECT (sift.maintain('facts_col'::regclass)).status AS st_col;
SELECT (sift.maintain('facts_scope'::regclass)).status AS st_scope;

DO $$
DECLARE
    q text := $q$
        SELECT count(*)::bigint, sum(f.val)
        FROM facts f
        WHERE f.deleted_at IS NULL
          AND f.ts BETWEEN date '2026-08-01' AND date '2026-08-31'
          AND f.ent_id IN (SELECT ent_id FROM mem1 WHERE deleted_at IS NULL AND g_id = 1)
          AND f.ent_id IN (SELECT id FROM ents WHERE tag = 't1')
    $q$;
    explain_opts text := CASE
        WHEN current_setting('server_version_num')::int >= 180000 THEN 'ANALYZE, SIFT, FORMAT JSON'
        ELSE 'ANALYZE, FORMAT JSON'
    END;
    plan_text text;
    diff_cnt bigint;
BEGIN
    EXECUTE 'SET LOCAL sift.enable_agg = off; SET LOCAL sift.enable_scan = off; SET LOCAL sift.enable_col_scan = off';
    EXECUTE 'CREATE TEMP TABLE exp1 ON COMMIT DROP AS ' || q;
    EXECUTE 'SET LOCAL sift.enable_agg = on; SET LOCAL sift.enable_scan = on; SET LOCAL sift.enable_col_scan = on';
    EXECUTE 'CREATE TEMP TABLE act1 ON COMMIT DROP AS ' || q;
    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM exp1 EXCEPT ALL SELECT * FROM act1)
        UNION ALL
        (SELECT * FROM act1 EXCEPT ALL SELECT * FROM exp1)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'parity mismatch: diff=%', diff_cnt;
    END IF;

    EXECUTE format('EXPLAIN (%s) %s', explain_opts, q) INTO plan_text;
    IF position('"Slug": "scope"' in plan_text) <> 0 THEN
        RAISE EXCEPTION 'expected indexed scope mem1 to be kept (not folded), got: %', plan_text;
    END IF;
    RAISE NOTICE 'cover_semi prefers indexed scope ok';
END $$;

DROP TABLE facts, mem1, ents;
