\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.test_create_format1 = off;
SET maintenance_work_mem = '1MB';
SET sift.agg_force = on;
CREATE FUNCTION pg_temp.ledger_work(OUT pages bigint, OUT records bigint)
RETURNS record AS '$libdir/pg_sift', 'sift_test_ledger_work' LANGUAGE C;
CREATE TABLE facts (id bigint PRIMARY KEY, k bigint NOT NULL, kind int, amount int);
CREATE INDEX base ON facts USING sift_col (id, k, kind, amount)
WITH (key_order = 'k', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('base', 1, NULL, 127, 1000) \g /dev/null
\set first 0
\set last 7
\ir test/common/sql/col/f2/ledger_window.sql
\set first 8
\set last 31
\ir test/common/sql/col/f2/ledger_window.sql
\set first 32
\set last 127
\ir test/common/sql/col/f2/ledger_window.sql
SELECT bool_and(backend_visits > 0) AND count(*) = 3 FROM sift._test_phases()
WHERE phase_id = 'col.derived.seek' AND unit = 'count'
  AND resource_id IN ('derived_cursor_open.visits', 'probe_leaf.visits', 'derived_cursor_find.visits');
DROP TABLE facts;
DROP EXTENSION pg_sift_test, pg_sift;
