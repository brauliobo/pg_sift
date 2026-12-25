-- A scope refresh must not relocate or rewrite parts written in the same pass.
-- Assert root_gen < max_cow_gen on every changing round, steady-state WAL
-- relative to round 1 (no absolute bytes), sift.check, and query parity.
SET client_min_messages = warning;

CREATE TABLE srsg_mem (
    id serial PRIMARY KEY,
    entity_id int NOT NULL,
    grp_id int NOT NULL,
    deleted_at timestamptz
);
CREATE UNIQUE INDEX srsg_mem_active_pairs ON srsg_mem (grp_id, entity_id) WHERE deleted_at IS NULL;

CREATE TABLE srsg_facts (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    k1 int NOT NULL,
    k2 int,
    ts date NOT NULL,
    deleted_at timestamptz,
    tag text,
    m jsonb
);

INSERT INTO srsg_mem (entity_id, grp_id)
SELECT DISTINCT
       ((abs(hashtext(g::text || ':' || i::text)) % 5000) + 1),
       g
FROM generate_series(1, 200) g,
     generate_series(1, 500) i
ON CONFLICT DO NOTHING;
INSERT INTO srsg_mem (entity_id, grp_id) VALUES (5001, 1);

CREATE INDEX srsg_facts_col ON srsg_facts USING sift_col (id, entity_id, k1, k2, ts, deleted_at, tag, m)
    WITH (key_order = 'entity_id, ts', paths = 'm.* float8', preagg = 'basic');

INSERT INTO srsg_facts (id, entity_id, k1, k2, ts, tag, m)
SELECT g,
       ((g - 1) % 5000) + 1,
       ((g - 1) % 5) + 1,
       ((g - 1) % 8) + 1,
       DATE '2024-01-01' + ((g - 1) % 180),
       't_' || ((g - 1) % 20),
       jsonb_build_object('a', (g % 10) + 1.0)
FROM generate_series(1, 20000) g;

INSERT INTO srsg_facts (id, entity_id, k1, k2, ts, tag, m)
VALUES (20001, 5001, 1, 1, DATE '2024-06-15', 't_0', '{"a": 5.0}');

VACUUM ANALYZE srsg_facts, srsg_mem;

CREATE INDEX srsg_scope ON srsg_facts USING sift_scope (entity_id, ts)
    WITH (
        base = 'srsg_facts_col',
        pairs = 'srsg_mem(entity_id, grp_id) using srsg_mem_active_pairs',
        dims = 'k1, tag',
        measures = 'k1, m.*: [6.0, 8.0]'
    ) WHERE deleted_at IS NULL;

CREATE TEMP TABLE srsg_metrics (
    round int PRIMARY KEY,
    wal_bytes bigint NOT NULL,
    root_gen bigint NOT NULL,
    max_cow_gen bigint NOT NULL
);

-- Round 1: no prior free holes
INSERT INTO srsg_facts (id, entity_id, k1, k2, ts, tag, m)
VALUES (900001, 5001, 1, 1, DATE '2024-06-16', 't_0', '{"a": 7.0}');
SELECT sift.col_promote('srsg_facts_col') \g /dev/null
SELECT pg_current_wal_insert_lsn() AS w0 \gset
SELECT * FROM sift.maintain('srsg_scope') \g /dev/null
SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), :'w0') AS wal_diff \gset
INSERT INTO srsg_metrics
SELECT 1, :wal_diff,
       (SELECT part_gen FROM sift.parts('srsg_scope') WHERE kind = 'immutable'),
       (SELECT max(part_gen) FROM sift.parts('srsg_scope') WHERE kind <> 'immutable');

-- Round 2: prior-round retired blocks now exist
INSERT INTO srsg_facts (id, entity_id, k1, k2, ts, tag, m)
VALUES (900002, 5001, 1, 1, DATE '2024-06-17', 't_0', '{"a": 7.0}');
SELECT sift.col_promote('srsg_facts_col') \g /dev/null
SELECT pg_current_wal_insert_lsn() AS w0 \gset
SELECT * FROM sift.maintain('srsg_scope') \g /dev/null
SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), :'w0') AS wal_diff \gset
INSERT INTO srsg_metrics
SELECT 2, :wal_diff,
       (SELECT part_gen FROM sift.parts('srsg_scope') WHERE kind = 'immutable'),
       (SELECT max(part_gen) FROM sift.parts('srsg_scope') WHERE kind <> 'immutable');

-- Round 3
INSERT INTO srsg_facts (id, entity_id, k1, k2, ts, tag, m)
VALUES (900003, 5001, 1, 1, DATE '2024-06-18', 't_0', '{"a": 7.0}');
SELECT sift.col_promote('srsg_facts_col') \g /dev/null
SELECT pg_current_wal_insert_lsn() AS w0 \gset
SELECT * FROM sift.maintain('srsg_scope') \g /dev/null
SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), :'w0') AS wal_diff \gset
INSERT INTO srsg_metrics
SELECT 3, :wal_diff,
       (SELECT part_gen FROM sift.parts('srsg_scope') WHERE kind = 'immutable'),
       (SELECT max(part_gen) FROM sift.parts('srsg_scope') WHERE kind <> 'immutable');

-- Round 4
INSERT INTO srsg_facts (id, entity_id, k1, k2, ts, tag, m)
VALUES (900004, 5001, 1, 1, DATE '2024-06-19', 't_0', '{"a": 7.0}');
SELECT sift.col_promote('srsg_facts_col') \g /dev/null
SELECT pg_current_wal_insert_lsn() AS w0 \gset
SELECT * FROM sift.maintain('srsg_scope') \g /dev/null
SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), :'w0') AS wal_diff \gset
INSERT INTO srsg_metrics
SELECT 4, :wal_diff,
       (SELECT part_gen FROM sift.parts('srsg_scope') WHERE kind = 'immutable'),
       (SELECT max(part_gen) FROM sift.parts('srsg_scope') WHERE kind <> 'immutable');

SELECT round,
       root_gen < max_cow_gen AS root_before_cow
FROM srsg_metrics
ORDER BY round;

SELECT (SELECT count(*) FROM srsg_metrics WHERE root_gen > max_cow_gen) = 0 AS no_same_pass_rewrite;
SELECT (SELECT wal_bytes FROM srsg_metrics WHERE round = 3) * 100
       <= (SELECT wal_bytes FROM srsg_metrics WHERE round = 1) * 135 AS steady_wal_ok;

SELECT * FROM sift.check('srsg_scope');

BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE srsg_on ON COMMIT DROP AS
SELECT f.k1, count(*) AS cnt, round(sum((f.m->>'a')::float8)::numeric, 6) AS sum_a
FROM srsg_facts f
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT m1.entity_id FROM srsg_mem m1 WHERE m1.grp_id = 1 AND m1.deleted_at IS NULL)
GROUP BY f.k1;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE srsg_off ON COMMIT DROP AS
SELECT f.k1, count(*) AS cnt, round(sum((f.m->>'a')::float8)::numeric, 6) AS sum_a
FROM srsg_facts f
WHERE f.deleted_at IS NULL
  AND f.entity_id IN (SELECT m1.entity_id FROM srsg_mem m1 WHERE m1.grp_id = 1 AND m1.deleted_at IS NULL)
GROUP BY f.k1;

SELECT count(*) AS parity_diff FROM (
    (SELECT * FROM srsg_on EXCEPT ALL SELECT * FROM srsg_off)
    UNION ALL
    (SELECT * FROM srsg_off EXCEPT ALL SELECT * FROM srsg_on)
) d;
COMMIT;

DROP TABLE srsg_facts CASCADE;
DROP TABLE srsg_mem CASCADE;
