\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET sift.async_maintenance = off;
SET client_min_messages = warning;

CREATE SCHEMA derived_lag_v3;
SET search_path = derived_lag_v3, public;

CREATE TABLE facts (
    id  int NOT NULL,
    k1  int NOT NULL,
    d1  date NOT NULL,
    c1  int NOT NULL,
    c2  int NOT NULL
);

INSERT INTO facts
SELECT m * 100 + i, m * 100 + i, DATE '2020-01-01' + m, i % 4, i
FROM generate_series(0, 40) AS m
CROSS JOIN generate_series(1, 50) AS i;

CREATE INDEX col_idx ON facts USING sift_col (id, k1, d1, c1, c2)
    WITH (key_order = 'd1', time_slice = '1 day', preagg = 'off', track_changes = 'ctid');

CREATE INDEX preagg_a ON facts USING sift_preagg (c1) INCLUDE (c2)
    WITH (granularity = 'granule');

-- 1. Clean state on v3 single-page out-of-line epoch ledger
SELECT 'clean',
       dirty_granules = 0 AS zero_dirty,
       NOT EXISTS (SELECT 1 FROM sift.health('preagg_a') WHERE check_name = 'derived_lag') AS no_lag
FROM sift.status('preagg_a');

-- 2. Single-row mutation + base maintain: lagging on 1 of 41 parts must keep exact dirty_granules and rich incremental lag detail
INSERT INTO facts VALUES (99999, 99999, DATE '2020-01-01', 1, 7);
SELECT 'base maintain', NOT busy FROM sift.maintain('col_idx');

SELECT 'lagging status',
       dirty_granules IS NOT NULL AND dirty_granules >= 1 AS has_dirty_granules,
       maint_due
FROM sift.status('preagg_a');

SELECT 'lagging health',
       severity,
       check_name,
       detail ~ 'incremental refresh' AS has_mode,
       detail ~ '1 dirty part\(s\)' AS has_parts,
       detail ~ 'dirty granule\(s\)' AS has_granules,
       detail ~ 'bytes to rewrite' AS has_bytes
FROM sift.health('preagg_a')
WHERE check_name = 'derived_lag';

-- 3. Derived maintain clears lag and dirty_granules
SELECT 'derived maintain', NOT busy FROM sift.maintain('preagg_a');

SELECT 'refreshed',
       dirty_granules = 0 AS zero_dirty,
       maint_due IS NULL AS no_due,
       NOT EXISTS (SELECT 1 FROM sift.health('preagg_a') WHERE check_name = 'derived_lag') AS no_lag
FROM sift.status('preagg_a');

DROP TABLE facts;
DROP SCHEMA derived_lag_v3;
DROP EXTENSION pg_sift;
