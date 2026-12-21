-- Single normal write with healthy recent maintenance must not escalate
-- derived_lag to warn (whether async maintenance is on or off); failing
-- worker, stale maintenance, or a backlog above the derived refresh budget
-- must warn.
\set ON_ERROR_STOP on
CREATE EXTENSION IF NOT EXISTS pg_sift;

CREATE TABLE mem1 (
    k1 int NOT NULL,
    ent_id int NOT NULL,
    PRIMARY KEY (k1, ent_id)
);
INSERT INTO mem1 SELECT (g % 5) + 1, g FROM generate_series(1, 50) g;

CREATE TABLE facts (
    id bigint PRIMARY KEY,
    ent_id int NOT NULL,
    ts timestamptz NOT NULL,
    val int NOT NULL
);
INSERT INTO facts
SELECT g,
       (g % 50) + 1,
       '2025-01-01'::timestamptz + ((g % 30) || ' days')::interval,
       (g % 100)
FROM generate_series(1, 5000) g;

CREATE INDEX facts_col_idx ON facts USING sift_col (id, ent_id, ts, val);
CREATE INDEX facts_preagg_idx ON facts USING sift_preagg (ent_id, val)
    WITH (base = 'facts_col_idx');
CREATE INDEX facts_scope_idx ON facts USING sift_scope (ent_id, ts)
    WITH (base = 'facts_col_idx', pairs = 'mem1(ent_id, k1)', measures = 'val');

DELETE FROM facts WHERE id = 5000;
VACUUM facts;
SELECT * FROM sift.maintain('facts_preagg_idx');
SELECT * FROM sift.maintain('facts_scope_idx');

SELECT 'clean_publish' AS phase, count(*) AS health_rows
FROM sift.health()
WHERE relation::text IN ('facts_preagg_idx', 'facts_scope_idx');

SET sift.async_maintenance = on;
UPDATE facts SET val = val + 1 WHERE id = 2;

SELECT 'async_on_single_write' AS phase, s.am, h.severity, h.check_name, i.health AS idx_health
FROM sift.health() h
JOIN sift.status() s ON s.relation = h.relation
JOIN sift.indexes i ON i.relation = h.relation
WHERE h.relation::text IN ('facts_preagg_idx', 'facts_scope_idx')
  AND h.check_name = 'derived_lag'
ORDER BY s.am;

SET sift.async_maintenance = off;
SELECT 'async_off_single_write' AS phase, s.am, h.severity, h.check_name, i.health AS idx_health
FROM sift.health() h
JOIN sift.status() s ON s.relation = h.relation
JOIN sift.indexes i ON i.relation = h.relation
WHERE h.relation::text IN ('facts_preagg_idx', 'facts_scope_idx')
  AND h.check_name = 'derived_lag'
ORDER BY s.am;
SET sift.async_maintenance = on;
SELECT 'synthetic_cases' AS phase, tc.name, h.severity, h.check_name
FROM (VALUES
    ('healthy_small_backlog', jsonb_build_object(
        'relation', 'facts_preagg_idx'::regclass::oid,
        'table_name', 'facts'::regclass::oid,
        'am', 'sift_preagg',
        'state', 'ready',
        'format_major', 2,
        'size_bytes', 8192,
        'quarantined', false,
        'maint_failures', 0,
        'live_rows', 5000,
        'dead_rows', 0,
        'dirty_rows', 1,
        'dirty_granules', 1,
        'last_maint_at', now(),
        'derived_lag', 'Derived index is 1 manifest version(s) behind its base'
    )),
    ('failing_worker', jsonb_build_object(
        'relation', 'facts_preagg_idx'::regclass::oid,
        'table_name', 'facts'::regclass::oid,
        'am', 'sift_preagg',
        'state', 'ready',
        'format_major', 2,
        'size_bytes', 8192,
        'quarantined', false,
        'maint_failures', 1,
        'live_rows', 5000,
        'dead_rows', 0,
        'dirty_rows', 1,
        'dirty_granules', 1,
        'last_maint_at', now(),
        'derived_lag', 'Derived index is 1 manifest version(s) behind its base'
    )),
    ('stale_maint', jsonb_build_object(
        'relation', 'facts_preagg_idx'::regclass::oid,
        'table_name', 'facts'::regclass::oid,
        'am', 'sift_preagg',
        'state', 'ready',
        'format_major', 2,
        'size_bytes', 8192,
        'quarantined', false,
        'maint_failures', 0,
        'live_rows', 5000,
        'dead_rows', 0,
        'dirty_rows', 1,
        'dirty_granules', 1,
        'last_maint_at', now() - interval '11 minutes',
        'derived_lag', 'Derived index is 1 manifest version(s) behind its base'
    )),
    ('large_backlog', jsonb_build_object(
        'relation', 'facts_preagg_idx'::regclass::oid,
        'table_name', 'facts'::regclass::oid,
        'am', 'sift_preagg',
        'state', 'ready',
        'format_major', 2,
        'size_bytes', 8192,
        'quarantined', false,
        'maint_failures', 0,
        'live_rows', 5000,
        'dead_rows', 0,
        'dirty_rows', 2000,
        'dirty_granules', 1,
        'last_maint_at', now(),
        'derived_lag', 'Derived index is 1 manifest version(s) behind its base'
    ))
) AS tc(name, st)
CROSS JOIN LATERAL sift_internal.health_over(jsonb_build_array(tc.st), 'facts_preagg_idx'::regclass) h
WHERE h.check_name = 'derived_lag'
ORDER BY tc.name;

DROP TABLE facts, mem1;
DROP EXTENSION pg_sift;
