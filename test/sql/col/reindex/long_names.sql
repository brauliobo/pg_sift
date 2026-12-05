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
DROP EXTENSION pg_sift_test;
