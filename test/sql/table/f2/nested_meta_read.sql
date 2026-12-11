\set ON_ERROR_STOP on
\pset format unaligned
SET client_min_messages = warning;
SET sift.test_create_format1 = off;

CREATE TABLE nmr (id int, note text, value_num int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO nmr SELECT i, 'n' || i, i FROM generate_series(1, 2000) i;
SELECT sift.promote('nmr') >= 0 AS promoted;
SELECT sift.maintain('nmr') IS NOT NULL AS maintained;

\c -
SET client_min_messages = warning;
SELECT count(*) = 0 AS checked_cold FROM sift.check('nmr');
CREATE INDEX nmr_idx ON nmr USING sift_col (id) WITH (track_changes = 'off');
\c -
SET client_min_messages = warning;
SELECT count(*) = 0 AS index_checked_cold FROM sift.check('nmr_idx', true);
SELECT count(*) = 2000 AND sum(value_num) = 2001000 AS rows_kept FROM nmr;
DROP TABLE nmr;

-- A temporary sift_table: its metapage is a local buffer, whose read leaves the interrupt holdoff as it was, so a statement timeout still cancels
CREATE TEMP TABLE nmr_tmp (id int, value_num int) USING sift_table;
INSERT INTO nmr_tmp SELECT i, i FROM generate_series(1, 100) i;
SELECT count(*) = 100 AND sum(value_num) = 5050 AS temp_rows FROM nmr_tmp;
SET statement_timeout = '300ms';
\set ON_ERROR_STOP off
SELECT pg_sleep(1.5);
\set ON_ERROR_STOP on
RESET statement_timeout;
DROP TABLE nmr_tmp;
