-- The diagnostics of 6.0 as ordinary roles and on the relations they do not describe: sift.cache_stats, sift.index_size_breakdown,
-- sift_internal.shrink_detail, sift.activity and sift.health on an index of format major 2 with rows and without, a partitioned index, an index
-- of Format 1, a BM25 index, a sift_table and a heap table. Shared pools are listed to members of pg_read_all_stats only.
CREATE EXTENSION pg_sift;
SET sift.test_create_format1 = off;
\set VERBOSITY terse
\set ECHO none
\ir test/common/sql/core/roles.sql
\set ECHO all
SELECT rr_roles_drop('rd_');
CREATE ROLE rd_own;
CREATE ROLE rd_stats IN ROLE pg_read_all_stats;
CREATE ROLE rd_rd;
CREATE ROLE rd_non;
CREATE SCHEMA rd AUTHORIZATION rd_own;
GRANT USAGE ON SCHEMA rd TO rd_stats, rd_rd, rd_non;

SET SESSION AUTHORIZATION rd_own;
CREATE TABLE rd.docs (id int PRIMARY KEY, body text, g int, v float8);
INSERT INTO rd.docs SELECT i, 'alpha beta ' || i, i % 3, i FROM generate_series(1, 300) i;
CREATE INDEX docs_bm ON rd.docs USING sift (body);
CREATE INDEX docs_col ON rd.docs USING sift_col (id, g, v);
CREATE TABLE rd.empty (id int, g int);
CREATE INDEX empty_col ON rd.empty USING sift_col (id, g);
CREATE TABLE rd.parted (id int, g int) PARTITION BY RANGE (id);
CREATE TABLE rd.parted_1 PARTITION OF rd.parted FOR VALUES FROM (0) TO (150);
CREATE TABLE rd.parted_2 PARTITION OF rd.parted FOR VALUES FROM (150) TO (400);
INSERT INTO rd.parted SELECT i, i % 5 FROM generate_series(1, 300) i;
CREATE INDEX parted_col ON rd.parted USING sift_col (id, g);
SET sift.test_create_format1 = on;
CREATE TABLE rd.old (id int, g int);
INSERT INTO rd.old SELECT i, i % 4 FROM generate_series(1, 300) i;
SET client_min_messages = warning;
CREATE INDEX old_col ON rd.old USING sift_col (id, g);
RESET client_min_messages;
SET sift.test_create_format1 = off;
CREATE TABLE rd.facts (id int, g int) USING sift_table;
INSERT INTO rd.facts SELECT i, i % 3 FROM generate_series(1, 300) i;
GRANT SELECT ON rd.docs, rd.empty, rd.parted, rd.old, rd.facts TO rd_rd;
RESET SESSION AUTHORIZATION;

-- every role may call each of them: the shared pools are listed to a member of pg_read_all_stats, the bytes and the quarantine of an index to a role
-- that may read its table; sift.activity and sift.health answer every role
SELECT * FROM rr_matrix(ARRAY['rd_own', 'rd_stats', 'rd_rd', 'rd_non'], $$
SELECT string_agg(DISTINCT scope, ',') FROM sift.cache_stats()
SELECT count(*) > 0 FROM sift.cache_stats('backend')
SELECT count(*), bool_and(bytes >= 0 AND pct_of_total BETWEEN 0 AND 100), bool_or(category LIKE 'granule%' AND bytes > 0) FROM sift.index_size_breakdown('rd.docs_col', true)
SELECT block_cause FROM sift_internal.shrink_detail('rd.docs_col')
SELECT kind FROM sift.activity()
SELECT count(*) FROM sift.health('rd.docs_col')
!SELECT * FROM sift.health()
$$);

-- the edge inputs, as the owner: an empty index of format major 2, a partitioned index, an index of Format 1, a BM25 index, a sift_table, a heap table
SELECT * FROM rr_matrix(ARRAY['rd_own'], $$
SELECT count(*), bool_or(category LIKE 'granule%' AND bytes > 0) FROM sift.index_size_breakdown('rd.empty_col', true)
SELECT count(*) FROM sift.index_size_breakdown('rd.parted_col')
SELECT count(*) FROM sift.index_size_breakdown('rd.old_col')
SELECT count(*) FROM sift.index_size_breakdown('rd.docs_bm')
SELECT count(*) FROM sift.index_size_breakdown('rd.facts')
SELECT count(*) FROM sift.index_size_breakdown('rd.docs')
SELECT block_cause FROM sift_internal.shrink_detail('rd.empty_col')
SELECT block_cause FROM sift_internal.shrink_detail('rd.parted_col')
SELECT block_cause FROM sift_internal.shrink_detail('rd.old_col')
SELECT block_cause FROM sift_internal.shrink_detail('rd.docs_bm')
SELECT block_cause FROM sift_internal.shrink_detail('rd.facts')
SELECT block_cause FROM sift_internal.shrink_detail('rd.docs')
SELECT count(*) FROM sift.health('rd.empty_col')
SELECT count(*) FROM sift.health('rd.parted_col')
SELECT severity, check_name FROM sift.health('rd.old_col')
SELECT count(*) FROM sift.health('rd.docs_bm')
SELECT count(*) FROM sift.health('rd.facts')
SELECT count(*) FROM sift.health('rd.docs')
$$);

DROP SCHEMA rd CASCADE;
DROP FUNCTION rr_run(text), rr_matrix(text[], text), rr_pushdown_diff(text[], text), rr_script(text[], text), rr_roles_drop(text);
DROP OWNED BY rd_own, rd_stats, rd_rd, rd_non;
DROP ROLE rd_own, rd_stats, rd_rd, rd_non;
DROP EXTENSION pg_sift;
