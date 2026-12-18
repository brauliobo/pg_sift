-- The advice of REINDEX for a connected index whose parent index is cut by key (key_cut) is the same as for any parent (col_advice_connect): the parent's insert horizon, which a stamp of the
-- child holds, counts the rows that came in whatever its partitions were merged into, and the journal counts the keys that went. Updates of other columns and the maintenance of the parent never advise.
CREATE EXTENSION pg_sift_test;
-- Format 1: key_cut partitions are Format 1.
SET sift.test_create_format1 = on;
SET max_parallel_workers_per_gather = 0;
SET jit = off; SET sift.test_col_partition_kb = 64;
SET work_mem = '16MB';
CREATE TABLE dim_a (id int PRIMARY KEY, name text, updated_at timestamptz, score int, pad text) WITH (autovacuum_enabled = false);
INSERT INTO dim_a SELECT i, 'p' || i, now(), i % 100, md5(i::text) FROM generate_series(1, 60000) i;
CREATE INDEX dim_a_col ON dim_a USING sift_col (id, name, score, pad) WITH (track_changes = 'id', key_cut = 'id');
CREATE TABLE facts (id int PRIMARY KEY, dim_a_id int, amount int, body text) WITH (autovacuum_enabled = false);
-- one row in ten points at a parent row the table does not have yet
INSERT INTO facts SELECT i, 1 + (i * 7919) % 66000, i % 5, 'c' || i FROM generate_series(1, 40000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, dim_a_id, amount) WITH (track_changes = 'id', connect = 'dim_a_id -> dim_a(id)');
VACUUM dim_a, facts;
SELECT sift.col_maintain('facts_col') AS filled;

\ir test/common/sql/col/advice_round.sql
SELECT pct, count(*) AS rounds, count(*) FILTER (WHERE due = 'stale connection') AS rounds_stale, count(*) FILTER (WHERE advice <> '-') AS rounds_advised, bool_and(same_rows) AS same_rows
	FROM trail GROUP BY pct ORDER BY pct;

-- parent rows that came since, beyond the share (the parent rows the orphans wait for): in the write buffer, in the segment its promotion wrote and in the base segment of the parent that a
-- merge put them into, they ask for the rewrite; a child whose segments were stamped before the horizon existed (sift.test_conn_no_horizon) is told only by the keys
INSERT INTO dim_a SELECT i, 'p' || i, now(), i % 100, md5(i::text) FROM generate_series(60001, 69000) i;
SELECT sift.col_maintenance_due('facts_col', true) AS due, advice('facts_col') <> '-' AS advised, same_rows() AS same_rows;
VACUUM dim_a;
SELECT sift.col_maintenance_due('facts_col', true) AS due, advice('facts_col') <> '-' AS advised, same_rows() AS same_rows;
SELECT sift.col_maintain('dim_a_col') AS parent_maintained;
SELECT sift.col_maintenance_due('facts_col', true) AS due, advice('facts_col') <> '-' AS advised, same_rows() AS same_rows;
SELECT sift.col_maintain('facts_col') AS rewritten;
SELECT advice('facts_col') AS advice, sift.col_maintenance_due('facts_col', true) AS due, same_rows() AS same_rows;

-- real changes of the parent keys beyond the share: the keys that went and the ones that came ask for the rewrite
UPDATE dim_a SET id = id + 100000 WHERE id % 100 < 15;
VACUUM dim_a, facts;
SELECT sift.col_maintain('dim_a_col') AS parent_maintained;
SELECT sift.col_maintenance_due('facts_col', true) AS due, advice('facts_col') AS advice, same_rows() AS same_rows;
SELECT sift.col_maintain('facts_col') AS rewritten;
SELECT advice('facts_col') AS advice, sift.col_maintenance_due('facts_col', true) AS due, same_rows() AS same_rows;

-- a child stamped before the horizon existed says nothing of the rows that came: not advised for them, whatever came; stamped again, it is told
SET sift.test_conn_no_horizon = on;
REINDEX INDEX facts_col;
RESET sift.test_conn_no_horizon;
INSERT INTO dim_a SELECT i, 'p' || i, now(), i % 100, md5(i::text) FROM generate_series(80001, 89000) i;
SELECT sift.col_maintenance_due('facts_col', true) AS due, advice('facts_col') <> '-' AS advised, same_rows() AS same_rows;
REINDEX INDEX facts_col;
INSERT INTO dim_a SELECT i, 'p' || i, now(), i % 100, md5(i::text) FROM generate_series(89001, 98000) i;
SELECT sift.col_maintenance_due('facts_col', true) AS due, advice('facts_col') <> '-' AS advised, same_rows() AS same_rows;

DROP TABLE trail, facts, dim_a CASCADE;
DROP FUNCTION advice(regclass), same_rows();
DROP EXTENSION pg_sift_test;
