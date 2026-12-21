\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
CREATE SCHEMA scope_aux_cow_reuse;
SET search_path = scope_aux_cow_reuse, public;

CREATE TABLE mem1 (
    id serial PRIMARY KEY,
    entity_id int NOT NULL,
    grp_id int NOT NULL,
    deleted_at timestamptz
);
CREATE UNIQUE INDEX mem1_active_pairs ON mem1 (grp_id, entity_id) WHERE deleted_at IS NULL;

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    k1 int NOT NULL,
    k2 int,
    ts date NOT NULL,
    deleted_at timestamptz,
    tag text,
    m jsonb
);

-- 5000 entities, 200 scopes, ~180k pseudo-random pairs + 1 isolated entity (5001) in scope 1
-- so route/dict spans multiple 64 KiB sub-chunks.
INSERT INTO mem1 (entity_id, grp_id)
SELECT DISTINCT
       ((abs(hashtext(g::text || ':' || i::text)) % 5000) + 1),
       g
FROM generate_series(1, 200) g,
     generate_series(1, 1000) i
ON CONFLICT DO NOTHING;
INSERT INTO mem1 (entity_id, grp_id) VALUES (5001, 1);

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, k1, k2, ts, deleted_at, tag, m)
    WITH (key_order = 'entity_id, ts', paths = 'm.* float8', preagg = 'basic');

INSERT INTO facts (id, entity_id, k1, k2, ts, tag, m)
SELECT g,
       ((g - 1) % 5000) + 1,
       ((g - 1) % 5) + 1,
       ((g - 1) % 8) + 1,
       DATE '2024-01-01' + ((g - 1) % 180),
       't_' || ((g - 1) % 20),
       jsonb_build_object('a', (g % 10) + 1.0)
FROM generate_series(1, 6000) g;

INSERT INTO facts (id, entity_id, k1, k2, ts, tag, m)
VALUES (20001, 5001, 1, 1, DATE '2024-06-15', 't_0', '{"a": 5.0}');

VACUUM ANALYZE facts, mem1;

CREATE INDEX scope_a ON facts USING sift_scope (entity_id, ts)
    WITH (
        base = 'facts_col',
        pairs = 'mem1(entity_id, grp_id) using mem1_active_pairs',
        dims = 'k1, tag',
        measures = 'k1, m.*: [6.0, 8.0]'
    ) WHERE deleted_at IS NULL;

-- Insert 1 fact row for isolated entity 5001 (only scope 1, zero mem1/dict changes).
INSERT INTO facts (id, entity_id, k1, k2, ts, tag, m)
VALUES (900001, 5001, 1, 1, DATE '2024-06-16', 't_0', '{"a": 7.0}');
SELECT sift.col_promote('facts_col') \g /dev/null
SELECT * FROM sift.maintain('scope_a') \g /dev/null

SELECT 'root_small_vs_cow',
       (SELECT bytes FROM sift.parts('scope_a') WHERE kind = 'immutable') * 10
         < (SELECT sum(bytes) FROM sift.parts('scope_a') WHERE kind = 'scope_chunk');

SELECT 'check_clean', count(*) = 0 FROM sift.check('scope_a');

BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE res_on ON COMMIT DROP AS
SELECT f.k1, count(*) AS cnt, round(sum((f.m->>'a')::float8)::numeric, 6) AS sum_a
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT m1.entity_id FROM mem1 m1 WHERE m1.grp_id = 1 AND m1.deleted_at IS NULL)
GROUP BY f.k1;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE res_off ON COMMIT DROP AS
SELECT f.k1, count(*) AS cnt, round(sum((f.m->>'a')::float8)::numeric, 6) AS sum_a
FROM facts f
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT m1.entity_id FROM mem1 m1 WHERE m1.grp_id = 1 AND m1.deleted_at IS NULL)
GROUP BY f.k1;

SELECT 'parity_match', count(*) = 0 FROM (
    (SELECT * FROM res_on EXCEPT ALL SELECT * FROM res_off)
    UNION ALL
    (SELECT * FROM res_off EXCEPT ALL SELECT * FROM res_on)
) d;
COMMIT;

-- Partial route/dict change: add a new member pair so unchanged sub-chunks are
-- reused while changed sub-chunks are rewritten.
INSERT INTO mem1 (entity_id, grp_id) VALUES (5001, 2);
SELECT * FROM sift.maintain('scope_a') \g /dev/null
SELECT 'partial_root_small_vs_cow',
       (SELECT bytes FROM sift.parts('scope_a') WHERE kind = 'immutable') * 10
         < (SELECT sum(bytes) FROM sift.parts('scope_a') WHERE kind = 'scope_chunk');
SELECT 'partial_check_clean', count(*) = 0 FROM sift.check('scope_a');

DROP TABLE facts, mem1;
DROP SCHEMA scope_aux_cow_reuse;
DROP EXTENSION pg_sift;
