\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
SET sift.async_maintenance = off;

CREATE TABLE pairs_a (member_id int, scope_key int, PRIMARY KEY (member_id, scope_key));
CREATE TABLE pairs_b (member_id int, scope_key int, PRIMARY KEY (member_id, scope_key));
INSERT INTO pairs_a VALUES (1, 10), (2, 20);
INSERT INTO pairs_b VALUES (1, 20), (2, 10);
CREATE TABLE scope_source (member_id int);
CREATE INDEX scope_a_idx ON scope_source USING sift_col (member_id)
	WITH (scope = 'scope_a: member_id -> pairs_a(member_id, scope_key)', track_changes = 'ctid');

CREATE TABLE facts (id int PRIMARY KEY, member_id int NOT NULL, v int) USING sift_table;
SELECT sift.table_set_option('facts', 'key_order', 'member_id, id');
SELECT sift.table_set_option('facts', 'scope',
	'scope_a: member_id -> pairs_a(member_id, scope_key); scope_b: member_id -> pairs_b(member_id, scope_key)');
INSERT INTO facts SELECT i, i % 2 + 1, i FROM generate_series(1, 1200) i;
VACUUM (FREEZE) facts;
SELECT scope_name, dirty_keys FROM sift.scope_stats('facts') ORDER BY scope_ord;

INSERT INTO facts VALUES (1201, 1, 100);
DELETE FROM facts WHERE id = 2;
UPDATE pairs_a SET scope_key = 10 WHERE member_id = 2;
CREATE INDEX scope_b_idx ON scope_source USING sift_col (member_id)
	WITH (scope = 'scope_b: member_id -> pairs_b(member_id, scope_key)', track_changes = 'ctid');
-- The small change to scope_a can wait while VACUUM builds scope_b.
VACUUM facts;
SELECT scope_name, dirty_keys FROM sift.scope_stats('facts') ORDER BY scope_ord;

DROP TABLE facts, scope_source, pairs_a, pairs_b;
