\set ON_ERROR_STOP on

CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.progress_notices = off;

-- Lowering refresh_delay on an async derived index must tighten an
-- already-queued debounce deadline rather than leaving it stuck at the old
-- delay.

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

CREATE INDEX preagg_delay ON facts USING sift_preagg (k1, date_trunc('month', ts))
    INCLUDE (val, id)
    WITH (base = facts_col, refresh = 'async', refresh_delay = 600000, refresh_threshold = 5000);

SET sift.async_maintenance = on;
UPDATE facts SET val = val + 1 WHERE id <= 50;
DELETE FROM facts WHERE id BETWEEN 51 AND 100;
INSERT INTO facts
SELECT 5000 + g, (g % 100) + 1, '2025-02-01'::timestamp, 50
FROM generate_series(1, 50) g;
SELECT count(*) FROM sift.maintain('facts_col');

SELECT count(*) FILTER (WHERE blocked_until > now() + interval '500 seconds') AS initially_debounced
FROM sift.activity(true)
WHERE relation = 'preagg_delay'::regclass AND job = 'derived_refresh';

ALTER INDEX preagg_delay SET (refresh_delay = 0);
UPDATE facts SET val = val + 1 WHERE id = 10;
SELECT count(*) FROM sift.maintain('facts_col');

SELECT count(*) FILTER (WHERE blocked_until > now() + interval '5 seconds') AS still_stuck
FROM sift.activity(true)
WHERE relation = 'preagg_delay'::regclass AND job = 'derived_refresh';

SET sift.async_maintenance = off;
DROP TABLE facts;
DROP EXTENSION pg_sift;
