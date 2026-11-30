-- A prepared transaction that drops a sift_col index leaves the look at the stores of its table to the maintenance: the next transaction of the session, which has nothing to do with the
-- table, commits without waiting for the lock the prepared transaction holds on it.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
\set VERBOSITY terse
CREATE TABLE ev (id int8, tenant_id int, v int);
INSERT INTO ev SELECT i, i % 4, i % 100 FROM generate_series(1, 2000) i;
CREATE INDEX ev_col ON ev USING sift_col (id, tenant_id, v);

BEGIN;
DROP INDEX ev_col;
PREPARE TRANSACTION 's107_keystore';
SET lock_timeout = '2s';
CREATE TEMP TABLE unrelated (a int);
RESET lock_timeout;
SELECT count(*) AS prepared FROM pg_prepared_xacts WHERE gid = 's107_keystore';
ROLLBACK PREPARED 's107_keystore';
SELECT count(*) AS index_kept FROM pg_class WHERE relname = 'ev_col';
SELECT count(*) AS rows FROM ev WHERE tenant_id = 1;

CREATE TABLE pairs (member_id int, grp text, PRIMARY KEY (member_id, grp));
INSERT INTO pairs VALUES (1, 'one'), (2, 'two');
CREATE INDEX pairs_col ON pairs USING sift_col (member_id, grp) WITH (track_changes = 'ctid');
CREATE INDEX ev_scope ON ev USING sift_col (tenant_id, v)
	WITH (scope = 'grp: tenant_id -> pairs(member_id, grp)', track_changes = 'ctid');
VACUUM ANALYZE ev, pairs;

\c -
SET sift.test_col_dict_shared = 1;
SET sift.agg_force = on;
SELECT count(*) AS rows FROM ev e JOIN pairs p ON p.member_id = e.tenant_id WHERE p.grp = 'one';

\c -
SET sift.agg_force = on;
SELECT hits AS hits_before FROM sift.shared_memory() WHERE name = 'sift_col_dict_ring' \gset
SELECT count(*) AS rows FROM ev e JOIN pairs p ON p.member_id = e.tenant_id WHERE p.grp = 'two';
SELECT hits > :hits_before AS shared_run_hit FROM sift.shared_memory() WHERE name = 'sift_col_dict_ring';

DROP TABLE ev, pairs;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
