-- Regression test for Sift Scope Union Semi-Probe reverse index selection
-- and via-leg predicate enforcement.
SET sift.test_create_format1 = off;
\pset format unaligned
SET client_min_messages = warning;
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '256MB';
SET sift.async_maintenance = off;
SET sift.parallel_scan = off;

CREATE TABLE ents (
    id     int PRIMARY KEY,
    tag    text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO ents (id, tag)
SELECT g, CASE WHEN g <= 10 THEN 'R1' ELSE 'R2' END
FROM generate_series(1, 5000) AS g;

CREATE TABLE mem1 (
    id         serial PRIMARY KEY,
    entity_id  int NOT NULL,
    k1         int NOT NULL,
    deleted_at timestamp
) WITH (autovacuum_enabled = false);

-- Non-btree sift_col index leading on entity_id created FIRST.
CREATE INDEX mem1_col_idx ON mem1
USING sift_col (id, entity_id, k1, deleted_at)
WITH (key_order = 'entity_id, k1', preagg = off);

-- Non-partial B-tree index on (entity_id, k1) created BEFORE any partial index.
CREATE INDEX mem1_entity_all_idx ON mem1 (entity_id, k1);

-- Partial active index used by scope_b's via clause (leads on k1, not entity_id).
CREATE INDEX mem1_active_k1_entity_idx ON mem1 (k1, entity_id) WHERE deleted_at IS NULL;

CREATE TABLE mem2 (
    id         serial PRIMARY KEY,
    entity_id  int,
    k1         int,
    k2         int NOT NULL,
    deleted_at timestamp
) WITH (autovacuum_enabled = false);
CREATE INDEX mem2_active_ent_k2_idx ON mem2 (entity_id, k2) WHERE deleted_at IS NULL AND entity_id IS NOT NULL;
CREATE INDEX mem2_active_k1_k2_idx  ON mem2 (k1, k2)        WHERE deleted_at IS NULL;

INSERT INTO mem2 (entity_id, k1, k2, deleted_at)
SELECT NULL, g, 100, NULL FROM generate_series(1, 200) AS g;

INSERT INTO mem1 (entity_id, k1, deleted_at)
SELECT 11 + ((g - 1) % 4990), 1 + ((g - 1) % 200), NULL
FROM generate_series(1, 50000) AS g;

-- Soft-deleted rows for entities 1..5 in k1 = 1; live rows for 6..10.
INSERT INTO mem1 (entity_id, k1, deleted_at)
SELECT g, 1, timestamp '2025-01-01 00:00:00' FROM generate_series(1, 5) AS g;
INSERT INTO mem1 (entity_id, k1, deleted_at)
SELECT g, 1, NULL FROM generate_series(6, 10) AS g;

CREATE TABLE facts (
    id         int PRIMARY KEY,
    entity_id  int NOT NULL,
    ts         date NOT NULL,
    deleted_at timestamp
) WITH (autovacuum_enabled = false);
INSERT INTO facts (id, entity_id, ts, deleted_at)
SELECT g, 1 + ((g - 1) % 5000), date '2025-01-01' + ((g - 1) % 30), NULL
FROM generate_series(1, 20000) AS g;

VACUUM ANALYZE ents, mem1, mem2, facts;

CREATE INDEX facts_col ON facts
USING sift_col (id, entity_id, ts, deleted_at)
WITH (key_order = 'entity_id, ts', preagg = off);

CREATE INDEX facts_scope_b ON facts
USING sift_scope (entity_id, ts)
WITH (
    base = facts_col,
    pairs = 'mem2(entity_id, k2) using mem2_active_ent_k2_idx | mem2(k1, k2) using mem2_active_k1_k2_idx via mem1(k1, entity_id) using mem1_active_k1_entity_idx'
)
WHERE (deleted_at IS NULL);

DO $$
DECLARE
    union_subq text := $u$
        SELECT m.entity_id
        FROM mem2 m
        WHERE m.deleted_at IS NULL AND m.k2 = 100 AND m.entity_id IS NOT NULL
        UNION
        SELECT m1.entity_id
        FROM mem2 m
        INNER JOIN mem1 m1 ON m1.k1 = m.k1 AND m1.deleted_at IS NULL
        WHERE m.deleted_at IS NULL AND m.k2 = 100
    $u$;
    explain_opts text;
    plan_txt text := '';
    line text;
    cnt_on int;
    cnt_off int;
    diff_cnt int;
    q text;
BEGIN
    SET LOCAL sift.enable_agg = on;
    IF current_setting('server_version_num')::int >= 180000 THEN
        explain_opts := 'COSTS OFF, SIFT';
    ELSE
        explain_opts := 'COSTS OFF';
    END IF;
    FOR line IN EXECUTE format(
        'EXPLAIN (%s) SELECT e.id FROM ents e WHERE e.tag = ''R1'' AND e.id IN (%s) ORDER BY e.id',
        explain_opts, union_subq
    ) LOOP
        plan_txt := plan_txt || line || E'\n';
    END LOOP;
    IF position('Sift Scope Union Semi-Probe' IN plan_txt) = 0 THEN
        RAISE EXCEPTION 'PRECONDITION FAIL: expected Sift Scope Union Semi-Probe, got:%', E'\n' || plan_txt;
    END IF;

    -- Case 1: soft-delete filter on via leg with sift_col + non-partial btree first.
    q := format(
        'SELECT e.id FROM ents e WHERE e.tag = ''R1'' AND e.id IN (%s) ORDER BY e.id',
        union_subq
    );
    SET LOCAL sift.enable_agg = on;
    DROP TABLE IF EXISTS _res_on;
    EXECUTE format('CREATE TEMP TABLE _res_on AS %s', q);
    SET LOCAL sift.enable_agg = off;
    DROP TABLE IF EXISTS _res_off;
    EXECUTE format('CREATE TEMP TABLE _res_off AS %s', q);
    SELECT count(*) INTO cnt_on FROM _res_on;
    SELECT count(*) INTO cnt_off FROM _res_off;
    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM _res_on EXCEPT ALL SELECT * FROM _res_off)
        UNION ALL
        (SELECT * FROM _res_off EXCEPT ALL SELECT * FROM _res_on)
    ) d;
    IF diff_cnt <> 0 OR cnt_off <> 5 THEN
        RAISE EXCEPTION 'non_partial_idx parity fail: on=% off=% diff=%', cnt_on, cnt_off, diff_cnt;
    END IF;

    -- Case 2: extra restrictlist qual must not be silently dropped.
    q := format(
        'SELECT e.id FROM ents e INNER JOIN (%s) u ON u.entity_id = e.id AND (e.id + u.entity_id) < 0 WHERE e.tag = ''R1'' ORDER BY e.id',
        union_subq
    );
    SET LOCAL sift.enable_agg = on;
    DROP TABLE IF EXISTS _res_on;
    EXECUTE format('CREATE TEMP TABLE _res_on AS %s', q);
    SET LOCAL sift.enable_agg = off;
    DROP TABLE IF EXISTS _res_off;
    EXECUTE format('CREATE TEMP TABLE _res_off AS %s', q);
    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM _res_on EXCEPT ALL SELECT * FROM _res_off)
        UNION ALL
        (SELECT * FROM _res_off EXCEPT ALL SELECT * FROM _res_on)
    ) d;
    IF diff_cnt <> 0 THEN
        RAISE EXCEPTION 'extra_restrictlist parity fail: diff=%', diff_cnt;
    END IF;

    -- Case 3: matching partial index on (entity_id, k1) WHERE deleted_at IS NULL.
    CREATE INDEX mem1_active_entity_k1_idx ON mem1 (entity_id, k1) WHERE deleted_at IS NULL;
    q := format(
        'SELECT e.id FROM ents e WHERE e.tag = ''R1'' AND e.id IN (%s) ORDER BY e.id',
        union_subq
    );
    SET LOCAL sift.enable_agg = on;
    DROP TABLE IF EXISTS _res_on;
    EXECUTE format('CREATE TEMP TABLE _res_on AS %s', q);
    SET LOCAL sift.enable_agg = off;
    DROP TABLE IF EXISTS _res_off;
    EXECUTE format('CREATE TEMP TABLE _res_off AS %s', q);
    SELECT count(*) INTO cnt_on FROM _res_on;
    SELECT count(*) INTO cnt_off FROM _res_off;
    SELECT count(*) INTO diff_cnt FROM (
        (SELECT * FROM _res_on EXCEPT ALL SELECT * FROM _res_off)
        UNION ALL
        (SELECT * FROM _res_off EXCEPT ALL SELECT * FROM _res_on)
    ) d;
    IF diff_cnt <> 0 OR cnt_off <> 5 THEN
        RAISE EXCEPTION 'partial_idx parity fail: on=% off=% diff=%', cnt_on, cnt_off, diff_cnt;
    END IF;

    RAISE NOTICE '[union_semi_probe_reverse_idx] PASS';
END $$;

DROP TABLE facts, ents, mem1, mem2;
