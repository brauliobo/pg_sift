-- sift.progress exposes subphase, rows_copied, rows_carried, rebuild_reasons,
-- and defer_reasons from ProgressRow alongside live phase/memory telemetry.

\set ON_ERROR_STOP on
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;

SELECT a.attname, format_type(a.atttypid, a.atttypmod) AS col_type
FROM pg_attribute a
JOIN pg_class c ON c.oid = a.attrelid
JOIN pg_namespace n ON n.oid = c.relnamespace
WHERE n.nspname = 'sift' AND c.relname = 'progress'
  AND a.attname IN ('subphase', 'rows_copied', 'rows_carried', 'rebuild_reasons', 'defer_reasons')
  AND a.attnum > 0 AND NOT a.attisdropped
ORDER BY a.attnum;

SELECT count(*) = 0 AS idle_clean
FROM sift.progress
WHERE subphase IS NOT NULL OR rows_copied > 0 OR rows_carried > 0
   OR rebuild_reasons IS NOT NULL OR defer_reasons IS NOT NULL;

CREATE TABLE facts (
    id  int NOT NULL,
    k1  int NOT NULL,
    d1  date NOT NULL,
    c1  int NOT NULL,
    c2  int NOT NULL
);

INSERT INTO facts
SELECT m * 100 + i, m * 100 + i, DATE '2020-01-01' + m, i % 4, i
FROM generate_series(0, 5) AS m
CROSS JOIN generate_series(1, 50) AS i;

CREATE INDEX facts_col_idx ON facts USING sift_col (id, k1, d1, c1, c2)
    WITH (key_order = 'd1', time_slice = '1 day', preagg = 'off', track_changes = 'ctid');

CREATE INDEX facts_preagg_idx ON facts USING sift_preagg (c1) INCLUDE (c2)
    WITH (granularity = 'granule');

INSERT INTO facts VALUES (99999, 99999, DATE '2020-01-01', 1, 7);
SELECT count(*) >= 0 AS ok FROM sift.maintain('facts_col_idx');
SELECT count(*) >= 0 AS ok FROM sift.maintain('facts_preagg_idx');

SELECT count(DISTINCT resource_id) = 5 AS telemetry_recorded
FROM sift.resource_usage()
WHERE source = 'last'
  AND resource_id IN ('rows.copied', 'rows.carried', 'refresh.rebuild', 'granules.candidate', 'granules.decoded');

DROP TABLE facts;
DROP EXTENSION pg_sift;
