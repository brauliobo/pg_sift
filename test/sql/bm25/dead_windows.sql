-- VACUUM streams a dead-posting table larger than one count batch. The same dictionary pass
-- handles dirty superblocks whose rows exceed the cache allowed by maintenance_work_mem.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE dw (id int, v text);
INSERT INTO dw SELECT g, 'common w' || (g % 11000) || ' x' || (g % 37) FROM generate_series(1, 400000) g;
CREATE INDEX dw_v ON dw USING sift (v) WITH (dead_rewrite_pct = 50);

-- a third of the docs, in every superblock
DELETE FROM dw WHERE id % 3 = 0;
SET maintenance_work_mem = '64kB';
SET sift.test_dead_windows = 0;
VACUUM dw;
SELECT current_setting('sift.test_dead_windows')::int = 1 AS counted_in_a_single_pass;
SELECT dead_docs > 0 AS has_dead, dirty FROM sift.segments('dw_v') WHERE kind = 'immutable';
-- verify the table under both memory budgets
SELECT sift.verify('dw_v', true) IS NOT NULL AS verified_in_windows;
RESET maintenance_work_mem;
SET sift.test_dead_windows = 0;
SELECT sift.verify('dw_v', true) IS NOT NULL AS verified_in_one_window;
SELECT current_setting('sift.test_dead_windows')::int AS windows_at_the_default_budget;

-- the scores follow the table: a search by a term of every doc, the live ones only
SELECT count(*) AS live_hits FROM dw WHERE v @@> 'common';
SELECT count(*) AS live_rows FROM dw;

DROP TABLE dw;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
