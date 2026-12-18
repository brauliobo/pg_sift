-- The options and declared paths of a sift_table go with it however it is dropped, also when no sql_drop event trigger fires:
-- the temporary tables that DISCARD TEMP, ON COMMIT DROP and the end of a session remove.
SET client_min_messages = warning;
CREATE TABLE gone(rel oid);

CREATE TEMP TABLE td_discard(id int, doc jsonb) USING sift_table;
SELECT sift.table_set_option('td_discard', 'key_order', 'id') IS NOT NULL AS option_set;
SELECT sift.table_set_paths('td_discard', 'doc', 'doc.k int4') IS NOT NULL AS paths_set;
INSERT INTO gone VALUES ('td_discard'::regclass);
SELECT count(*) AS rows_before FROM sift.table_option_values WHERE rel::oid IN (SELECT rel FROM gone);
DISCARD TEMP;
SELECT count(*) AS options_after_discard FROM sift.table_option_values WHERE rel::oid IN (SELECT rel FROM gone);
SELECT count(*) AS paths_after_discard FROM sift.table_paths WHERE relid::oid IN (SELECT rel FROM gone);

BEGIN;
CREATE TEMP TABLE td_commit(id int, doc jsonb) USING sift_table ON COMMIT DROP;
SELECT sift.table_set_option('td_commit', 'key_order', 'id') IS NOT NULL AS option_set;
SELECT sift.table_set_paths('td_commit', 'doc', 'doc.k int4') IS NOT NULL AS paths_set;
INSERT INTO gone VALUES ('td_commit'::regclass);
COMMIT;
SELECT count(*) AS options_after_commit_drop FROM sift.table_option_values WHERE rel::oid IN (SELECT rel FROM gone);
SELECT count(*) AS paths_after_commit_drop FROM sift.table_paths WHERE relid::oid IN (SELECT rel FROM gone);

-- a plain DROP still forgets them, and a table that is not dropped keeps its own
CREATE TABLE td_kept(id int) USING sift_table;
CREATE TABLE td_dropped(id int) USING sift_table;
SELECT sift.table_set_option('td_kept', 'key_order', 'id') IS NOT NULL AS kept_set;
SELECT sift.table_set_option('td_dropped', 'key_order', 'id') IS NOT NULL AS dropped_set;
INSERT INTO gone VALUES ('td_dropped'::regclass);
DROP TABLE td_dropped;
SELECT count(*) AS options_of_dropped FROM sift.table_option_values WHERE rel::oid IN (SELECT rel FROM gone);
SELECT rel, name, value FROM sift.table_option_values WHERE rel::oid = 'td_kept'::regclass;
DROP TABLE td_kept, gone;
