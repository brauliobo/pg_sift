-- VACUUM streams a dead-posting table larger than one count batch across multiple windows
-- of dirty superblocks. Inline padding spreads the rows across 4352 heap pages.
\pset format unaligned
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_maintenance_workers = 0;

CREATE TABLE docs (id int, body text, label text STORAGE PLAIN);
INSERT INTO docs
SELECT g, format('common w%1$s x%1$s y%1$s z%1$s a%1$s b%1$s', (g - 1) / 3), repeat('x', 5000)
FROM generate_series(1, 4352) g;
CREATE INDEX docs_search ON docs USING sift (body) WITH (dead_rewrite_pct = 50);

-- a third of the docs, in every superblock
DELETE FROM docs WHERE id % 3 = 0;
SET maintenance_work_mem = '64kB';
SET sift.test_dead_windows = 0;
VACUUM docs;
SELECT current_setting('sift.test_dead_windows')::int > 1 AS counted_in_windows;
SELECT dead_docs > 0 AS has_dead, dirty FROM sift.segments('docs_search') WHERE kind = 'immutable';
-- verify the table under both memory budgets
SELECT sift.verify('docs_search', true) IS NOT NULL AS verified_in_windows;
RESET maintenance_work_mem;
SET sift.test_dead_windows = 0;
SELECT sift.verify('docs_search', true) IS NOT NULL AS verified_in_one_window;
SELECT current_setting('sift.test_dead_windows')::int AS windows_at_the_default_budget;

-- the scores follow the table: a search by a term of every doc, the live ones only
SELECT count(*) AS live_hits FROM docs WHERE body @@> 'common';
SELECT count(*) AS live_rows FROM docs;

DROP TABLE docs;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
