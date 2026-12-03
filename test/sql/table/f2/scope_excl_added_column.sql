-- A sift_table scope read with a NULL filter on a column added after the first parts were written, once with a NULL default and once with a set one (every row
-- of those parts then holds it: the filter IS NULL takes none of them). Groups 1 to 3 have members in the parts before and after the column, group 4 only after:
-- a key of group 4 reads the summary and the changes since it (Corrected with changes), and once the parts after the column have deleted rows the summary is
-- read with the excluded rows of a part whose zones of the column no read loaded yet. Each read is compared with the heap (sift.enable_agg off).
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';
\ir test/common/sql/agg/scope/same.sql

CREATE TABLE grp (item_id int NOT NULL, grp_id int NOT NULL, PRIMARY KEY (item_id, grp_id)) WITH (autovacuum_enabled = false);
INSERT INTO grp SELECT i, 1 + i % 3 FROM generate_series(1, 90) i;
INSERT INTO grp SELECT i, 4 FROM generate_series(91, 120) i;
CREATE TABLE grp_source (item_id int);
CREATE INDEX grp_journal ON grp_source USING sift_col (item_id) WITH (scope = 'grp_id: item_id -> grp(item_id, grp_id)', track_changes = 'ctid');
ANALYZE grp;

CREATE TABLE facts_n (id int PRIMARY KEY, item_id int NOT NULL, ts timestamp NOT NULL, amount int NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE facts_d (LIKE facts_n INCLUDING ALL) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option(t, 'scope', 'grp_id: item_id -> grp(item_id, grp_id)') FROM unnest(ARRAY['facts_n', 'facts_d']) t;
INSERT INTO facts_n SELECT i, 1 + i % 90, TIMESTAMP '2025-01-01' + i * interval '5 minutes', i % 10 FROM generate_series(1, 30000) i;
INSERT INTO facts_d SELECT * FROM facts_n;
VACUUM (FREEZE) facts_n, facts_d;
ALTER TABLE facts_n ADD COLUMN deleted_at timestamp;
ALTER TABLE facts_d ADD COLUMN deleted_at timestamp DEFAULT TIMESTAMP '2024-01-01';
INSERT INTO facts_n SELECT i, 1 + i % 120, TIMESTAMP '2025-01-01' + i * interval '5 minutes', i % 10, CASE WHEN i % 40 = 0 THEN TIMESTAMP '2025-06-01' END
	FROM generate_series(30001, 60000) i;
INSERT INTO facts_d SELECT * FROM facts_n WHERE id > 30000;
VACUUM (FREEZE, ANALYZE) facts_n, facts_d;

SELECT scope_same('SELECT count(*), sum(f.amount) FROM facts_n f JOIN grp g ON g.item_id = f.item_id WHERE g.grp_id = 2 AND f.deleted_at IS NULL');
SELECT scope_same('SELECT count(*), sum(f.amount) FROM facts_d f JOIN grp g ON g.item_id = f.item_id WHERE g.grp_id = 2 AND f.deleted_at IS NULL');
SELECT scope_same('SELECT count(*), sum(f.amount) FROM facts_n f JOIN grp g ON g.item_id = f.item_id WHERE g.grp_id = 2');
SELECT scope_same('SELECT count(*), sum(f.amount) FROM facts_d f JOIN grp g ON g.item_id = f.item_id WHERE g.grp_id = 2 AND f.deleted_at IS NOT NULL');
SELECT scope_same('SELECT date_trunc(''month'', f.ts), count(*) FROM facts_d f JOIN grp g ON g.item_id = f.item_id WHERE g.grp_id = 1 AND f.deleted_at IS NULL GROUP BY 1');
SELECT scope_same('SELECT count(*), sum(f.amount) FROM facts_n f JOIN grp g ON g.item_id = f.item_id WHERE g.grp_id = 4 AND f.deleted_at IS NULL');
SELECT scope_same('SELECT count(*), sum(f.amount) FROM facts_d f JOIN grp g ON g.item_id = f.item_id WHERE g.grp_id = 4 AND f.deleted_at IS NULL');

-- deleted and soft deleted rows of the last members of group 4 (the parts keep a member's rows together): the granules of its first members hold none
UPDATE facts_n SET deleted_at = TIMESTAMP '2025-07-01' WHERE item_id = 120 AND id % 7 = 0;
UPDATE facts_d SET deleted_at = TIMESTAMP '2025-07-01' WHERE item_id = 120 AND id % 7 = 0;
DELETE FROM facts_n WHERE item_id = 119 AND id % 5 = 0;
DELETE FROM facts_d WHERE item_id = 119 AND id % 5 = 0;
SELECT scope_same('SELECT count(*), sum(f.amount) FROM facts_n f JOIN grp g ON g.item_id = f.item_id WHERE g.grp_id = 4 AND f.deleted_at IS NULL');
SELECT scope_same('SELECT count(*), sum(f.amount) FROM facts_d f JOIN grp g ON g.item_id = f.item_id WHERE g.grp_id = 4 AND f.deleted_at IS NULL');
SELECT scope_same('SELECT count(*), sum(f.amount) FROM facts_d f JOIN grp g ON g.item_id = f.item_id WHERE g.grp_id = 2 AND f.deleted_at IS NULL');

-- the summary refreshed over the deleted rows
VACUUM facts_n, facts_d;
SELECT scope_same('SELECT count(*), sum(f.amount) FROM facts_n f JOIN grp g ON g.item_id = f.item_id WHERE g.grp_id = 4 AND f.deleted_at IS NULL');
SELECT scope_same('SELECT count(*), sum(f.amount) FROM facts_d f JOIN grp g ON g.item_id = f.item_id WHERE g.grp_id = 4 AND f.deleted_at IS NULL');
SELECT scope_same('SELECT count(*), sum(f.amount) FROM facts_d f JOIN grp g ON g.item_id = f.item_id WHERE g.grp_id = 2 AND f.deleted_at IS NULL');
SELECT scope_same('SELECT count(*), sum(f.amount) FROM facts_n f JOIN grp g ON g.item_id = f.item_id WHERE g.grp_id = 2');

DROP FUNCTION scope_same;
DROP TABLE facts_n, facts_d, grp_source, grp;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
