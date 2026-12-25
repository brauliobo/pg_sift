-- Regression test: Scope Route matches EXISTS-filtered MATERIALIZED CTEs by
-- scope key and falls back across sibling sift_scope indexes for member-based
-- routing when probing a covering sift_preagg index.

SET sift.test_create_format1 = off;
\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;
LOAD 'pg_sift';
SET jit = off;
SET max_parallel_workers_per_gather = 0;
SET synchronize_seqscans = off;
SET work_mem = '256MB';

DROP TABLE IF EXISTS mem2, mem1, ents, facts CASCADE;

CREATE TABLE mem1 (k1 int NOT NULL, ent_id int NOT NULL);
CREATE TABLE mem2 (k2 int NOT NULL, ent_id int NOT NULL);
CREATE TABLE ents (ent_id int PRIMARY KEY, grp int NOT NULL);
CREATE TABLE facts (
    id      bigint NOT NULL,
    ent_id  int NOT NULL,
    d       date NOT NULL,
    c1      int NOT NULL,
    val     bigint NOT NULL
);

INSERT INTO ents SELECT e, (e - 1) / 8 + 1 FROM generate_series(1, 64) e;
-- mem1(k1 = 1) = {1, 33} lives in 1 date bucket (1-2 granules).
INSERT INTO mem1 VALUES (1, 1), (1, 33);
INSERT INTO mem1 SELECT 2, e FROM generate_series(1, 16) e;
-- mem2(k2 = 1) = {1..16} omits ent_id = 33.
INSERT INTO mem2 SELECT 1, e FROM generate_series(1, 16) e;
CREATE UNIQUE INDEX mem1_pk ON mem1 (ent_id, k1);
CREATE UNIQUE INDEX mem2_pk ON mem2 (ent_id, k2);

INSERT INTO facts
SELECT ((g - 1) * 8192 + (slot * 4096) + i)::bigint,
       g + slot * 32,
       date '2025-01-01' + (g - 1),
       (i % 4) + 1,
       ((i % 10) + 1)::bigint
FROM generate_series(1, 32) g,
     generate_series(0, 1) slot,
     generate_series(1, 4096) i;

VACUUM (FREEZE, ANALYZE) facts, mem1, mem2, ents;

SET client_min_messages = warning;
CREATE INDEX col_idx ON facts USING sift_col (id, ent_id, d, c1, val)
  WITH (key_order = 'd, ent_id');
CREATE INDEX scope_a ON facts USING sift_scope (ent_id, d)
  WITH (base = col_idx, pairs = 'mem1(ent_id, k1)', measures = 'val', refresh = 'manual');
-- scope_b is created after scope_a so it appears first in fact->indexlist.
CREATE INDEX scope_b ON facts USING sift_scope (ent_id, d)
  WITH (base = col_idx, pairs = 'mem2(ent_id, k2)', measures = 'val', refresh = 'manual');
CREATE INDEX preagg_a ON facts USING sift_preagg (ent_id, c1) INCLUDE (val)
  WITH (base = col_idx, measures = 'count(*), sum(val)', granularity = 'granule');
ANALYZE facts, mem1, mem2, ents;
RESET client_min_messages;

DO $$
DECLARE
    q_exists text := $q$
        WITH s AS MATERIALIZED (
            SELECT e.ent_id
            FROM ents e
            WHERE EXISTS (
                SELECT 1 FROM mem1 m
                WHERE m.ent_id = e.ent_id AND m.k1 = 1
            )
        )
        SELECT c1, count(*) AS cnt, sum(val) AS tot
        FROM facts
        WHERE ent_id IN (SELECT ent_id FROM s)
        GROUP BY c1
        ORDER BY c1
    $q$;
    q_member text := $q$
        WITH s AS MATERIALIZED (
            SELECT e.ent_id
            FROM ents e
            WHERE e.ent_id IN (1, 33)
        )
        SELECT c1, count(*) AS cnt, sum(val) AS tot
        FROM facts
        WHERE ent_id IN (SELECT ent_id FROM s)
        GROUP BY c1
        ORDER BY c1
    $q$;
    check_sift  bool := current_setting('server_version_num')::int >= 180000;
    label       text;
    qtext       text;
    on_rows     jsonb;
    off_rows    jsonb;
    plan        jsonb;
    node        jsonb;
    scope_route text;
    kept        int;
    derived_idx text;
    direct_grans int;
BEGIN
    FOR label, qtext IN
        SELECT * FROM (VALUES
            ('exists_cte', q_exists),
            ('member_sibling_cte', q_member)
        ) AS v(label, qtext)
    LOOP
        EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', qtext) INTO on_rows;
        SET LOCAL sift.enable_agg = off;
        EXECUTE format('SELECT coalesce(jsonb_agg(t), ''[]''::jsonb) FROM (%s) t', qtext) INTO off_rows;
        SET LOCAL sift.enable_agg = on;
        IF on_rows IS DISTINCT FROM off_rows THEN
            RAISE EXCEPTION '[%] parity mismatch: on=% off=%', label, on_rows, off_rows;
        END IF;

        EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || qtext INTO plan;
        node := jsonb_path_query_first(plan, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
        derived_idx := node->>'Derived Index';
        scope_route := node->>'Scope Route';
        kept := COALESCE((node->>'Scope Granules Kept')::int, -1);
        IF derived_idx IS DISTINCT FROM 'preagg_a'
           OR scope_route IS DISTINCT FROM 'scope_a (_scope)'
           OR kept < 0 OR kept > 4 THEN
            RAISE EXCEPTION '[%] route fail: derived=% route=% kept=%',
                label, derived_idx, scope_route, kept;
        END IF;
        IF check_sift THEN
            direct_grans := COALESCE((node->'Sift'->'Derived Coverage'->>'Direct Granules')::int, -1);
            IF direct_grans < 0 OR direct_grans > 4 THEN
                RAISE EXCEPTION '[%] direct preagg granules fail: direct=%', label, direct_grans;
            END IF;
        END IF;
        RAISE NOTICE '%: ok', label;
    END LOOP;
END $$;

DROP TABLE mem2, mem1, ents, facts CASCADE;
DROP EXTENSION pg_sift;
