-- requires: build col
SET client_min_messages = warning;
SET sift.test_create_format1 = off;

CREATE TABLE journal_parent (k int PRIMARY KEY, v int);
CREATE TABLE journal_child (id int PRIMARY KEY, k int);
CREATE INDEX journal_parent_col ON journal_parent USING sift_col (k, v) WITH (track_changes = 'k');
SET sift.test_dsm_fail = 'journal_make';
DO $$
BEGIN
	CREATE INDEX journal_child_col ON journal_child USING sift_col (id, k) WITH (connect = 'k -> journal_parent(k)');
	RAISE EXCEPTION 'journal_make did not fail';
EXCEPTION WHEN disk_full THEN
	IF SQLERRM <> 'sift test: journal anchor was not published (journal_make)' THEN
		RAISE;
	END IF;
END $$;
RESET sift.test_dsm_fail;

\pset format unaligned
\pset tuples_only on
SELECT count(*) FROM sift.check('journal_parent_col', true);
CREATE INDEX journal_child_col ON journal_child USING sift_col (id, k) WITH (connect = 'k -> journal_parent(k)');
SELECT lineage IS NOT NULL FROM sift.col_connection_state('journal_parent_col');
DROP TABLE journal_child, journal_parent;
