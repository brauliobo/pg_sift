-- The metapage of a Format 2.0 index keeps the hash of the leaves its options name (src/col/f2/rel_ops.c). A rename of a column whose leaves are kept under its name (a jsonb path) and
-- the options of an empty index change that hash; the catalog takes the change back when the transaction or the savepoint rolls back, so the metapage takes it only at commit. An index
-- whose hash differs from its catalog is stale and serves no read: a rollback must leave it serving, a commit must leave it serving under the new names.
CREATE EXTENSION pg_sift_helpers;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;
SET client_min_messages = warning;

CREATE TABLE sh (id int, doc jsonb) WITH (autovacuum_enabled = off);
INSERT INTO sh SELECT g, jsonb_build_object('k', g % 7) FROM generate_series(1, 2000) g;
CREATE INDEX sh_col ON sh USING sift_col (id, doc) WITH (paths = 'doc.k int4');
ANALYZE sh;
CREATE FUNCTION sh_serves(col text) RETURNS TABLE (pushed boolean, same boolean) LANGUAGE sql AS $$
	SELECT sift_helpers.plan_mentions_siftagg(q), sift_helpers.agg_equals_normal_all(q)
	FROM (SELECT format('SELECT (%I->>''k'')::int4 AS k, count(*) FROM sh GROUP BY 1', col) AS q) x $$;
SELECT * FROM sh_serves('doc');

-- a rename rolled back with its transaction
BEGIN;
ALTER TABLE sh RENAME COLUMN doc TO body;
SELECT * FROM sh_serves('body');
ROLLBACK;
SELECT * FROM sh_serves('doc');

-- a rename rolled back with its savepoint, in a transaction that commits
BEGIN;
SAVEPOINT s;
ALTER TABLE sh RENAME COLUMN doc TO body;
ROLLBACK TO SAVEPOINT s;
COMMIT;
SELECT * FROM sh_serves('doc');

-- a rename in a savepoint that is released, in a transaction that commits; then one that a later statement of its transaction fails
BEGIN;
SAVEPOINT s;
ALTER TABLE sh RENAME COLUMN doc TO body;
RELEASE SAVEPOINT s;
COMMIT;
SELECT * FROM sh_serves('body');
BEGIN;
ALTER TABLE sh RENAME COLUMN body TO doc;
SELECT 1 / 0;
COMMIT;
SELECT * FROM sh_serves('body');

-- a rename cannot be prepared: ROLLBACK PREPARED could not take the metapage back. The transaction rolls back and the index serves the names it had
BEGIN;
ALTER TABLE sh RENAME COLUMN body TO doc;
PREPARE TRANSACTION 'sh_rename';
SELECT * FROM sh_serves('body');

-- a REINDEX after a rename in one transaction writes the hash of the new names, which its commit keeps
BEGIN;
ALTER TABLE sh RENAME COLUMN body TO doc;
REINDEX INDEX sh_col;
COMMIT;
SELECT * FROM sh_serves('doc');

-- a REINDEX in a savepoint that rolls back takes its metapage back with it: the rename before it still writes the hash of the new names at commit
BEGIN;
ALTER TABLE sh RENAME COLUMN doc TO body;
SAVEPOINT s;
REINDEX INDEX sh_col;
ROLLBACK TO SAVEPOINT s;
COMMIT;
SELECT * FROM sh_serves('body');

-- the paths of an empty index, set and rolled back
CREATE TABLE she (id int, doc jsonb) WITH (autovacuum_enabled = off);
CREATE INDEX she_col ON she USING sift_col (id, doc) WITH (paths = 'doc.k int4');
BEGIN;
ALTER INDEX she_col SET (paths = 'doc.j int4');
ROLLBACK;
INSERT INTO she SELECT g, jsonb_build_object('k', g % 3) FROM generate_series(1, 300) g;
SELECT sift_helpers.plan_mentions_siftagg('SELECT (doc->>''k'')::int4 AS k, count(*) FROM she GROUP BY 1') AS pushed;

DROP TABLE sh, she;
DROP FUNCTION sh_serves(text);
DROP EXTENSION pg_sift_helpers;
