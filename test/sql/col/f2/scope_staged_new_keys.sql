\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
CREATE SCHEMA scope_incremental;
SET search_path = scope_incremental, public;
\set extra_keys 27
\ir test/common/sql/col/f2/scope_staged.sql
SELECT * FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT 'incremental refresh settled',NOT more AND NOT busy FROM step('rollup',10,sift._test_f2_step_budget()::int-1048576);
SELECT 'fits without rebuilding',full_builds=0 FROM sift._test_f2_scope_refresh_stats(false);
SELECT 'widened map clean',count(*)=0 FROM sift.check('rollup',true);
DROP SCHEMA scope_incremental CASCADE;

\set extra_keys 123
CREATE SCHEMA scope_staged_new_keys;
SET search_path = scope_staged_new_keys, public;
\ir test/common/sql/col/f2/scope_staged.sql
SELECT * FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT * FROM sift._test_mem_highwater(true) \g /dev/null
CREATE TEMP TABLE steps AS SELECT 0 i,false more,0::bigint wal WITH NO DATA;
SELECT format('INSERT INTO steps SELECT %s,s.more,s.wal_bytes FROM step(''rollup'',10,%s) s;',
 i,sift._test_f2_step_budget()::int-1048576) FROM generate_series(1,6) i \gexec
SELECT 'settles within five steps',bool_or(NOT more) FILTER (WHERE i<=5) FROM steps;
SELECT 'idle after it settles',bool_and(NOT more AND wal=0) FROM steps WHERE i=6;
SELECT 'one staged build started',sum(begins)=1 FROM sift._test_mem_highwater() WHERE scope='scope pair map';
SELECT 'one build completed',full_builds=1 FROM sift._test_f2_scope_refresh_stats(false);
SELECT 'groups match plain PostgreSQL',pg_temp.derived_same(
 'SELECT g,count(*),sum(x),sum((attrs->>''p'')::float8),sum((attrs->>''r'')::float8) FROM generate_series(0,15) g,
  LATERAL (SELECT f.x,f.attrs FROM facts f WHERE f.m IN (SELECT m FROM links WHERE k=g AND active)) t GROUP BY g');
SELECT 'check clean',count(*)=0 FROM sift.check('rollup',true);
DROP SCHEMA scope_staged_new_keys CASCADE;
DROP EXTENSION pg_sift_test, pg_sift;
