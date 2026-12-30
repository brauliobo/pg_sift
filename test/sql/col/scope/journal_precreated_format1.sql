\set ON_ERROR_STOP on
\pset pager off

-- A sift_col index with track_changes = 'ctid' and connect = 'off' is routed to Format 1 at build
-- time whether or not a sift_scope index already exists, so pre-creating it or
-- restoring it in pg_dump order reuses it instead of spawning a duplicate
-- Format 1 journal. Its format_note also reports that it stays in Format 1.

-- Case 1: pre-created journal before CREATE INDEX ... USING sift_scope
BEGIN;
CREATE TABLE mem1_jpre (
    entity_id int NOT NULL,
    grp_id int NOT NULL,
    deleted_at timestamptz
);
CREATE UNIQUE INDEX mem1_jpre_active_pairs ON mem1_jpre (grp_id, entity_id) WHERE deleted_at IS NULL;

CREATE TABLE facts_jpre (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    val double precision
);

INSERT INTO mem1_jpre (entity_id, grp_id)
SELECT e, (e % 3) + 1 FROM generate_series(1, 30) e;

INSERT INTO facts_jpre (id, entity_id, ts, val)
SELECT g, ((g - 1) % 30) + 1, DATE '2025-01-01' + ((g - 1) % 60), (g % 10) + 1.0
FROM generate_series(1, 3000) g;

CREATE INDEX mem1_jpre_jrnl ON mem1_jpre USING sift_col (entity_id, grp_id)
    WITH (track_changes = 'ctid', connect = 'off');

CREATE INDEX facts_jpre_col ON facts_jpre USING sift_col (id, entity_id, ts, deleted_at, val)
    WITH (key_order = 'entity_id, ts', preagg = 'basic');

CREATE INDEX scope_a_jpre ON facts_jpre USING sift_scope (entity_id, ts)
    WITH (
        base = 'facts_jpre_col',
        pairs = 'mem1_jpre(entity_id, grp_id) using mem1_jpre_active_pairs',
        measures = 'val'
    ) WHERE deleted_at IS NULL;
COMMIT;

INSERT INTO mem1_jpre (entity_id, grp_id) VALUES (1, 1);
SELECT count(*) > 0 AS maintained FROM sift.maintain('scope_a_jpre');

BEGIN ISOLATION LEVEL REPEATABLE READ;
SET LOCAL sift.enable_agg = on;
SET LOCAL sift.enable_scan = on;
SET LOCAL sift.enable_col_scan = on;
CREATE TEMP TABLE res_on ON COMMIT DROP AS
SELECT m.grp_id, count(*)::bigint AS cnt, round(sum(f.val)::numeric, 6) AS s
FROM facts_jpre f
JOIN mem1_jpre m ON m.entity_id = f.entity_id AND m.deleted_at IS NULL
WHERE f.deleted_at IS NULL
GROUP BY m.grp_id;

SET LOCAL sift.enable_agg = off;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_col_scan = off;
CREATE TEMP TABLE res_off ON COMMIT DROP AS
SELECT m.grp_id, count(*)::bigint AS cnt, round(sum(f.val)::numeric, 6) AS s
FROM facts_jpre f
JOIN mem1_jpre m ON m.entity_id = f.entity_id AND m.deleted_at IS NULL
WHERE f.deleted_at IS NULL
GROUP BY m.grp_id;

SELECT count(*) AS diff_cnt FROM (
    (TABLE res_on EXCEPT ALL TABLE res_off)
    UNION ALL
    (TABLE res_off EXCEPT ALL TABLE res_on)
) d;
COMMIT;

SELECT count(*) AS jrnl_cnt,
       bool_and(si.format LIKE '1.%') AS all_f1,
       bool_and(si.format_note NOT LIKE '%upgrades to Format 2%') AS no_f2_upgrade_note
FROM pg_index i
JOIN pg_class c ON c.oid = i.indexrelid
JOIN pg_am am ON am.oid = c.relam
LEFT JOIN sift.indexes si ON si.relation = c.oid
WHERE i.indrelid = 'mem1_jpre'::regclass
  AND am.amname = 'sift_col';

-- Case 2: pg_dump-style restore order (separate statements, journal built before scope)
CREATE TABLE mem1_jrst (
    entity_id int NOT NULL,
    grp_id int NOT NULL,
    deleted_at timestamptz
);
CREATE TABLE facts_jrst (
    id bigint PRIMARY KEY,
    entity_id int NOT NULL,
    ts date NOT NULL,
    deleted_at timestamptz,
    val double precision
);
INSERT INTO mem1_jrst (entity_id, grp_id)
SELECT e, (e % 3) + 1 FROM generate_series(1, 20) e;
INSERT INTO facts_jrst (id, entity_id, ts, val)
SELECT g, ((g - 1) % 20) + 1, DATE '2025-02-01' + ((g - 1) % 30), (g % 5) + 1.0
FROM generate_series(1, 500) g;

CREATE UNIQUE INDEX mem1_jrst_active_pairs ON mem1_jrst (grp_id, entity_id) WHERE deleted_at IS NULL;
CREATE INDEX mem1_jrst_jrnl ON mem1_jrst USING sift_col (entity_id, grp_id)
    WITH (track_changes = 'ctid', connect = 'off');
CREATE INDEX facts_jrst_col ON facts_jrst USING sift_col (id, entity_id, ts, deleted_at, val)
    WITH (key_order = 'entity_id, ts', preagg = 'basic');
CREATE INDEX scope_a_jrst ON facts_jrst USING sift_scope (entity_id, ts)
    WITH (
        base = 'facts_jrst_col',
        pairs = 'mem1_jrst(entity_id, grp_id) using mem1_jrst_active_pairs',
        measures = 'val'
    ) WHERE deleted_at IS NULL;

SELECT count(*) AS jrnl_cnt,
       bool_and(si.format LIKE '1.%') AS all_f1,
       bool_and(si.format_note NOT LIKE '%upgrades to Format 2%') AS no_f2_upgrade_note
FROM pg_index i
JOIN pg_class c ON c.oid = i.indexrelid
JOIN pg_am am ON am.oid = c.relam
LEFT JOIN sift.indexes si ON si.relation = c.oid
WHERE i.indrelid = 'mem1_jrst'::regclass
  AND am.amname = 'sift_col';

DROP TABLE facts_jpre CASCADE;
DROP TABLE mem1_jpre CASCADE;
DROP TABLE facts_jrst CASCADE;
DROP TABLE mem1_jrst CASCADE;
