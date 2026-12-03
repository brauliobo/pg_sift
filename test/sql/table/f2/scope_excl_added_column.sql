-- A sift_table scope read with a filter on a column added after the first parts were written: those parts have no chunk of it, so every row of theirs holds the
-- default of the column (NULL here: live) and its zones are never read there. Each read is compared with the heap (sift.enable_agg off).
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';
\ir test/common/sql/agg/scope/same.sql

CREATE TABLE grp (item_id int NOT NULL, grp_id int NOT NULL, PRIMARY KEY (item_id, grp_id)) WITH (autovacuum_enabled = false);
INSERT INTO grp SELECT i, 1 + i % 3 FROM generate_series(1, 90) i;
CREATE TABLE grp_source (item_id int);
CREATE INDEX grp_journal ON grp_source USING sift_col (item_id) WITH (scope = 'grp_id: item_id -> grp(item_id, grp_id)', track_changes = 'ctid');

CREATE TABLE facts (id int PRIMARY KEY, item_id int NOT NULL, ts timestamp NOT NULL, amount int NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('facts', 'scope', 'grp_id: item_id -> grp(item_id, grp_id)');
INSERT INTO facts SELECT i, 1 + i % 90, TIMESTAMP '2025-01-01' + i * interval '5 minutes', i % 10 FROM generate_series(1, 30000) i;
VACUUM (FREEZE) facts;
ALTER TABLE facts ADD COLUMN deleted_at timestamp;
INSERT INTO facts SELECT i, 1 + i % 90, TIMESTAMP '2025-01-01' + i * interval '5 minutes', i % 10, CASE WHEN i % 40 = 0 THEN TIMESTAMP '2025-06-01' END
	FROM generate_series(30001, 60000) i;
VACUUM (FREEZE, ANALYZE) facts;
ANALYZE grp;

SELECT scope_same('SELECT count(*), sum(f.amount) FROM facts f JOIN grp g ON g.item_id = f.item_id WHERE g.grp_id = 2 AND f.deleted_at IS NULL');
SELECT scope_same('SELECT count(*), sum(f.amount) FROM facts f JOIN grp g ON g.item_id = f.item_id WHERE g.grp_id = 2');
SELECT scope_same('SELECT count(*) FROM facts f JOIN grp g ON g.item_id = f.item_id WHERE g.grp_id = 2 AND f.deleted_at IS NOT NULL');
SELECT scope_same('SELECT date_trunc(''month'', f.ts), count(*) FROM facts f JOIN grp g ON g.item_id = f.item_id WHERE g.grp_id = 1 AND f.deleted_at IS NULL GROUP BY 1');

DROP FUNCTION scope_same;
DROP TABLE facts, grp_source, grp;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
