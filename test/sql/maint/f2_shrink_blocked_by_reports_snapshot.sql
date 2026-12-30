-- F2 indexes (sift_col, sift_preagg, sift_scope) must report the live
-- quarantine blocker ('snapshot') in sift.status().shrink_blocked_by and
-- sift.space().shrink_blocked_by while free_bytes are pinned in quarantine by
-- an open snapshot, and clear it back to NULL once the snapshot ends.

\set ON_ERROR_STOP on
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TABLE mem1 (
    k1 int NOT NULL,
    ent_id int NOT NULL,
    PRIMARY KEY (k1, ent_id)
);
INSERT INTO mem1 SELECT g, g FROM generate_series(1, 300) g;

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    ent_id int NOT NULL,
    ts timestamptz NOT NULL,
    val int NOT NULL,
    pad text NOT NULL
);
INSERT INTO facts
SELECT g,
       (g % 300) + 1,
       '2024-01-01'::timestamptz + ((g % 365) || ' days')::interval,
       (g % 100),
       md5(g::text) || md5((g * 7)::text)
FROM generate_series(1, 30000) g;

CREATE INDEX facts_col_idx ON facts USING sift_col (id, ent_id, ts, val, pad);
CREATE INDEX facts_preagg_idx ON facts USING sift_preagg (ent_id, val)
    WITH (base = 'facts_col_idx');
CREATE INDEX facts_scope_idx ON facts USING sift_scope (ent_id, ts)
    WITH (base = 'facts_col_idx', pairs = 'mem1(ent_id, k1)', measures = 'val');

UPDATE facts SET val = val + 1 WHERE ent_id = 1;
SELECT count(*) >= 0 AS ok FROM sift.maintain('facts_col_idx');
SELECT count(*) >= 0 AS ok FROM sift.maintain('facts_preagg_idx');
SELECT count(*) >= 0 AS ok FROM sift.maintain('facts_scope_idx');

UPDATE facts SET val = val + 1 WHERE ent_id = 2;
UPDATE facts SET val = val + 1 WHERE ent_id = 3;

BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SELECT count(*) FROM mem1;

SELECT count(*) >= 0 AS ok FROM sift.maintain('facts_col_idx');
SELECT count(*) >= 0 AS ok FROM sift.maintain('facts_preagg_idx');
SELECT count(*) >= 0 AS ok FROM sift.maintain('facts_scope_idx');

SELECT s.am,
       d.quarantine_blocks > 0 AS has_quarantine,
       d.block_cause,
       s.shrink_blocked_by AS status_blocked,
       sp.shrink_blocked_by AS space_blocked
FROM sift.status() s
CROSS JOIN LATERAL sift_internal.shrink_detail(s.relation) d
CROSS JOIN LATERAL sift.space(s.relation) sp
WHERE s.relation::text IN ('facts_col_idx', 'facts_preagg_idx', 'facts_scope_idx')
ORDER BY s.am;

COMMIT;

SELECT count(*) >= 0 AS ok FROM sift.maintain('facts_col_idx');
SELECT count(*) >= 0 AS ok FROM sift.maintain('facts_preagg_idx');
SELECT count(*) >= 0 AS ok FROM sift.maintain('facts_scope_idx');

SELECT s.am,
       d.block_cause,
       s.shrink_blocked_by AS status_blocked,
       sp.shrink_blocked_by AS space_blocked
FROM sift.status() s
CROSS JOIN LATERAL sift_internal.shrink_detail(s.relation) d
CROSS JOIN LATERAL sift.space(s.relation) sp
WHERE s.relation::text IN ('facts_col_idx', 'facts_preagg_idx', 'facts_scope_idx')
ORDER BY s.am;

DROP TABLE facts, mem1;
DROP EXTENSION pg_sift;
