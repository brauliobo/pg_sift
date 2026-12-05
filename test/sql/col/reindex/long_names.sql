-- REINDEX INDEX CONCURRENTLY names its copy <name>_ccnew, cut so it fits NAMEDATALEN - 1 bytes: an index whose name is long (an auto-named scope journal is) has a copy that is still
-- known as the copy of that index. It stays in the format its connections read (a scope journal and a parent of Format 1 stay 1.x, a parent of Format 2.0 keeps its key
-- journal), also while the triggers of the table are disabled.
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.test_create_format1 = off;

CREATE TABLE pairs_of_members_and_tenants_long (member int NOT NULL, tenant int NOT NULL, PRIMARY KEY (member, tenant));
INSERT INTO pairs_of_members_and_tenants_long SELECT m, 1 + m % 10 FROM generate_series(1, 200) m;
CREATE TABLE facts (id int PRIMARY KEY, member int, at timestamp, v int);
INSERT INTO facts SELECT i, 1 + i % 200, timestamp '2024-01-01' + i * interval '1 minute', i FROM generate_series(1, 5000) i;
CREATE INDEX facts_scope ON facts USING sift_col (id, member, at, v) WITH (scope = 'tenant: member -> pairs_of_members_and_tenants_long(member, tenant)');
SELECT relation::regclass::text AS journal FROM sift.indexes WHERE relation::text ~ 'journal' \gset
SELECT length(:'journal') AS journal_name_bytes;
REINDEX INDEX CONCURRENTLY :"journal";
ALTER TABLE pairs_of_members_and_tenants_long DISABLE TRIGGER ALL;
REINDEX INDEX CONCURRENTLY :"journal";
ALTER TABLE pairs_of_members_and_tenants_long ENABLE TRIGGER ALL;
SELECT format FROM sift.indexes WHERE relation::text = :'journal';
DROP TABLE facts, pairs_of_members_and_tenants_long;

CREATE TABLE dim (k int PRIMARY KEY, a int, b int) WITH (autovacuum_enabled = false);
INSERT INTO dim SELECT i, i % 7, i % 3 FROM generate_series(0, 699) i;
CREATE TABLE ev (id int PRIMARY KEY, k int, v int) WITH (autovacuum_enabled = false);
INSERT INTO ev SELECT i, i % 750, i % 11 FROM generate_series(1, 3000) i;
CREATE INDEX dim_parent_with_a_name_long_enough_that_its_copy_name_is_cut_x ON dim USING sift_col (k, a, b);
CREATE INDEX ev_col ON ev USING sift_col (id, k, v) WITH (connect = 'k -> dim(k)');
REINDEX INDEX CONCURRENTLY dim_parent_with_a_name_long_enough_that_its_copy_name_is_cut_x;
SELECT format_major, (SELECT lineage IS NOT NULL FROM sift.col_connection_state('dim_parent_with_a_name_long_enough_that_its_copy_name_is_cut_x')) AS journal
	FROM sift.status('dim_parent_with_a_name_long_enough_that_its_copy_name_is_cut_x');
DELETE FROM dim WHERE k % 53 = 0;
SELECT records > 0 AS deletes_journaled FROM sift.col_connection_state('dim_parent_with_a_name_long_enough_that_its_copy_name_is_cut_x');
DROP INDEX ev_col, dim_parent_with_a_name_long_enough_that_its_copy_name_is_cut_x;

SET sift.test_create_format1 = on;
CREATE INDEX dim_parent_with_a_name_long_enough_that_its_copy_name_is_cut_x ON dim USING sift_col (k, a, b);
CREATE INDEX ev_col ON ev USING sift_col (id, k, v) WITH (connect = 'k -> dim(k)');
SET sift.test_create_format1 = off;
REINDEX INDEX CONCURRENTLY dim_parent_with_a_name_long_enough_that_its_copy_name_is_cut_x;
ALTER TABLE dim DISABLE TRIGGER ALL;
REINDEX INDEX CONCURRENTLY dim_parent_with_a_name_long_enough_that_its_copy_name_is_cut_x;
ALTER TABLE dim ENABLE TRIGGER ALL;
SELECT format_major FROM sift.status('dim_parent_with_a_name_long_enough_that_its_copy_name_is_cut_x');
DROP TABLE ev, dim;

-- The copy is the copy of the one index whose definition it has: same-prefix names that differ by INCLUDE, a predicate or an expression are not it, a name taken by another
-- index makes the copy <cut>_ccnew1, a name that holds _ccnew is cut at its last one, and a name is cut at a character. The journal of the parent is complete after the swap.
SET sift.test_create_format1 = off;
CREATE TABLE dim (k int PRIMARY KEY, a int, b int, c int) WITH (autovacuum_enabled = false, fillfactor = 50);
INSERT INTO dim SELECT i, i % 7, i % 3, i FROM generate_series(0, 699) i;
CREATE TABLE ev (id int PRIMARY KEY, k int, v int) WITH (autovacuum_enabled = false);
INSERT INTO ev SELECT i, i % 750, i % 11 FROM generate_series(1, 3000) i;
CREATE VIEW parents AS SELECT relname, length(relname) AS bytes, s.lineage IS NOT NULL AS journal, s.stamp
	FROM pg_class c JOIN pg_index i ON i.indexrelid = c.oid AND i.indrelid = 'dim'::regclass AND i.indisvalid JOIN pg_am a ON a.oid = c.relam AND a.amname = 'sift_col',
	sift.col_connection_state(c.oid) s ORDER BY 1;
CREATE INDEX dim_parent_with_a_name_long_enough_that_its_copy_name_is_cut_1 ON dim USING sift_col (k, a, b) INCLUDE (c);
CREATE INDEX dim_parent_with_a_name_long_enough_that_its_copy_name_is_cut_2 ON dim USING sift_col (k, a, b);
CREATE INDEX dim_parent_with_a_name_long_enough_that_its_copy_name_is_cut_3 ON dim USING sift_col (k, a, b) WHERE a < 100;
CREATE INDEX dim_parent_with_a_name_long_enough_that_its_copy_name_is_cut_4 ON dim USING sift_col (k, a, (b + 1));
CREATE INDEX ev_col ON ev USING sift_col (id, k, v) WITH (connect = 'k -> dim(k)');
SELECT left('dim_parent_with_a_name_long_enough_that_its_copy_name_is_cut_1', 57) || '_ccnew' AS taken \gset
CREATE INDEX :"taken" ON dim (k);
REINDEX INDEX CONCURRENTLY dim_parent_with_a_name_long_enough_that_its_copy_name_is_cut_1;
DROP INDEX :"taken";
UPDATE dim SET b = b + 1 WHERE k < 20;
UPDATE dim SET a = a + 1 WHERE k BETWEEN 20 AND 40;
DELETE FROM dim WHERE k % 53 = 0;
TABLE parents;
DROP INDEX ev_col, dim_parent_with_a_name_long_enough_that_its_copy_name_is_cut_1, dim_parent_with_a_name_long_enough_that_its_copy_name_is_cut_2,
	dim_parent_with_a_name_long_enough_that_its_copy_name_is_cut_3, dim_parent_with_a_name_long_enough_that_its_copy_name_is_cut_4;

CREATE INDEX dim_ccnew_a ON dim USING sift_col (k, a, b);
CREATE INDEX ev_col ON ev USING sift_col (id, k, v) WITH (connect = 'k -> dim(k)');
REINDEX INDEX CONCURRENTLY dim_ccnew_a;
UPDATE dim SET b = b + 1 WHERE k < 20;
TABLE parents;
DROP INDEX ev_col, dim_ccnew_a;

SELECT 'dim_' || repeat('x', 52) || 'éyyy' AS utf8 \gset
CREATE INDEX :"utf8" ON dim USING sift_col (k, a, b);
CREATE INDEX ev_col ON ev USING sift_col (id, k, v) WITH (connect = 'k -> dim(k)');
REINDEX INDEX CONCURRENTLY :"utf8";
UPDATE dim SET b = b + 1 WHERE k < 20;
SELECT octet_length(relname) AS utf8_bytes, journal, stamp FROM parents;
DROP INDEX ev_col, :"utf8";

-- A copy that a REINDEX CONCURRENTLY left behind (ready, not valid) hears what the parent hears, and the next REINDEX names its copy _ccnew1
CREATE INDEX dim_col ON dim USING sift_col (k, a, b);
CREATE INDEX ev_col ON ev USING sift_col (id, k, v) WITH (connect = 'k -> dim(k)');
CREATE INDEX dim_col_ccnew ON dim USING sift_col (k, a, b);
UPDATE pg_index SET indisvalid = false WHERE indexrelid = 'dim_col_ccnew'::regclass;
UPDATE dim SET b = b + 1 WHERE k < 20;
UPDATE dim SET a = a + 1 WHERE k BETWEEN 20 AND 40;
DELETE FROM dim WHERE k % 47 = 0;
REINDEX INDEX CONCURRENTLY dim_col;
UPDATE dim SET b = b + 1 WHERE k BETWEEN 100 AND 120;
UPDATE dim SET k = k + 10000 WHERE k BETWEEN 200 AND 205;
DELETE FROM dim WHERE k % 31 = 0;
TABLE parents;
SET sift.enable_agg = off;
CREATE TABLE heap_join AS SELECT dim.a, count(*), sum(ev.v) FROM ev JOIN dim ON dim.k = ev.k GROUP BY 1;
RESET sift.enable_agg;
SET sift.agg_force = on;
SELECT count(*) AS differ FROM ((SELECT dim.a, count(*), sum(ev.v) FROM ev JOIN dim ON dim.k = ev.k GROUP BY 1 EXCEPT TABLE heap_join)
	UNION ALL (TABLE heap_join EXCEPT SELECT dim.a, count(*), sum(ev.v) FROM ev JOIN dim ON dim.k = ev.k GROUP BY 1)) d;
RESET sift.agg_force;
DROP VIEW parents;
DROP TABLE heap_join;
DROP TABLE ev, dim;
DROP EXTENSION pg_sift_test;
