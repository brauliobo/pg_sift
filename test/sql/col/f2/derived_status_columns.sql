\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET sift.async_maintenance = off;
SET client_min_messages = warning;

CREATE SCHEMA derived_status_cols;
SET search_path = derived_status_cols, public;

CREATE TABLE facts (
    id  bigint PRIMARY KEY,
    k1  bigint NOT NULL,
    c1  int NOT NULL,
    c2  int NOT NULL
);

CREATE TABLE ents (
    k1  bigint NOT NULL,
    k2  int NOT NULL,
    PRIMARY KEY (k1, k2)
);

INSERT INTO facts
SELECT i, (i % 50) + 1, i % 5, (i % 100) + 1
FROM generate_series(1, 2000) AS i;

INSERT INTO ents
SELECT e, (e % 4) + 1
FROM generate_series(1, 50) AS e;

CREATE INDEX col_idx ON facts USING sift_col (id, k1, c1, c2)
    WITH (key_order = 'k1', preagg = 'off', track_changes = 'ctid');

VACUUM (FREEZE, ANALYZE) facts;
VACUUM (FREEZE, ANALYZE) ents;

CREATE INDEX preagg_a ON facts USING sift_preagg (c1) INCLUDE (c2);
CREATE INDEX scope_a  ON facts USING sift_scope (k1)
    WITH (pairs = 'derived_status_cols.ents(k1, k2) using ents_pkey', dims = 'c1', measures = 'c2');
CREATE INDEX proj_a   ON facts USING sift_proj (c1, c2);

-- 1. Clean state right after build: non-NULL space/utilization/structural stats and scopes = 1, stale_scopes = 0 on sift_scope
SELECT 'clean', am,
       scopes,
       stale_scopes,
       maint_due,
       b_per_row > 0 AS has_bpr,
       util_pct > 0 AND util_pct <= 100 AS has_util,
       struct_pending_blocks = 0 AS zero_struct_pending
FROM sift.status()
WHERE relation IN ('preagg_a'::regclass, 'scope_a'::regclass, 'proj_a'::regclass)
ORDER BY am;

SELECT 'clean stale_scope health', count(*)
FROM sift.health('scope_a')
WHERE check_name = 'stale_scope';

-- 2. Mutate base + pairs and advance base manifest so derived indexes lag behind base
INSERT INTO facts
SELECT i, (i % 50) + 1, i % 5, (i % 100) + 1
FROM generate_series(2001, 2400) AS i;

INSERT INTO ents VALUES (50, 99);

SELECT 'base maintain', NOT busy FROM sift.maintain('col_idx');

SELECT 'lagging', am,
       scopes,
       stale_scopes,
       maint_due,
       b_per_row > 0 AS has_bpr,
       util_pct > 0 AND util_pct <= 100 AS has_util,
       struct_pending_blocks = 0 AS zero_struct_pending
FROM sift.status()
WHERE relation IN ('preagg_a'::regclass, 'scope_a'::regclass, 'proj_a'::regclass)
ORDER BY am;

SELECT 'lagging stale_scope health', severity, check_name, detail
FROM sift.health('scope_a')
WHERE check_name = 'stale_scope';

-- 3. Maintain derived indexes: stale_scopes and maint_due clear
SELECT 'derived maintain', rel::text, NOT busy
FROM (VALUES ('preagg_a'::regclass), ('proj_a'::regclass), ('scope_a'::regclass)) t(rel)
CROSS JOIN LATERAL sift.maintain(t.rel)
ORDER BY 2;

SELECT 'refreshed', am,
       scopes,
       stale_scopes,
       maint_due,
       b_per_row > 0 AS has_bpr,
       util_pct > 0 AND util_pct <= 100 AS has_util,
       struct_pending_blocks = 0 AS zero_struct_pending
FROM sift.status()
WHERE relation IN ('preagg_a'::regclass, 'scope_a'::regclass, 'proj_a'::regclass)
ORDER BY am;

SELECT 'refreshed stale_scope health', count(*)
FROM sift.health('scope_a')
WHERE check_name = 'stale_scope';

DROP TABLE facts, ents;
DROP SCHEMA derived_status_cols;
DROP EXTENSION pg_sift;
