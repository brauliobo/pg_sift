\set ON_ERROR_STOP on

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.progress_notices = off;

-- Switching a derived index to refresh = 'manual' (or re-setting manual on an
-- already-manual index) must drop any queued derived_refresh slot and must not
-- wake a new async refresh.

CREATE TABLE facts (
    id int PRIMARY KEY,
    k1 int NOT NULL,
    ts timestamp NOT NULL,
    val int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT g, (g % 100) + 1,
       '2025-01-01'::timestamp + ((g % 180) || ' days')::interval,
       (g % 50) + 1
FROM generate_series(1, 5000) g;
VACUUM facts;

CREATE INDEX facts_col ON facts USING sift_col (id, k1, ts, val)
    WITH (key_order = 'k1, ts');

CREATE INDEX preagg_a ON facts USING sift_preagg (k1, date_trunc('month', ts))
    INCLUDE (val, id)
    WITH (base = facts_col, refresh = 'async', refresh_delay = 600000, refresh_threshold = 5000);

CREATE INDEX preagg_b ON facts USING sift_preagg (k1, date_trunc('month', ts))
    INCLUDE (val, id)
    WITH (base = facts_col, refresh = 'manual');

UPDATE facts SET val = val + 1 WHERE id <= 50;
SELECT count(*) FROM sift.maintain('facts_col');

ALTER INDEX preagg_a SET (refresh = 'manual');
ALTER INDEX preagg_b SET (refresh = 'manual');

SELECT relname, job
FROM sift.activity(true) a
JOIN pg_class c ON c.oid = a.relation
WHERE c.relname IN ('preagg_a', 'preagg_b') AND job = 'derived_refresh'
ORDER BY relname;

SELECT c.relname, COALESCE(w.runs, 0) AS runs, COALESCE(w.total_bytes_written, 0) AS bytes
FROM pg_class c
LEFT JOIN sift.workers w ON w.index = c.oid
WHERE c.relname IN ('preagg_a', 'preagg_b')
ORDER BY c.relname;

DROP TABLE facts;
DROP EXTENSION pg_sift;
