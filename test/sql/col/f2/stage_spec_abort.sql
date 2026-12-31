-- A speculative insertion (INSERT ... ON CONFLICT) that lost its race is withdrawn after the stage wrote its row: the stage keeps a delete of the row, dead to every snapshot at once, and the
-- deletes are written when they reach the limit. The withdrawals run at the sizes around that limit (work_mem 64kB: 4096 deletes).
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET work_mem = '64kB';
CREATE FUNCTION spec_abort_burst(index regclass, n int4, tid_base int8) RETURNS void LANGUAGE C STRICT AS 'pg_sift', 'sift_test_f2_stage_spec_abort';
CREATE TABLE sa (v int);
CREATE INDEX sa_idx ON sa USING sift_store_test (v);
SELECT sift._test_f2_init('sa_idx');
SELECT count(spec_abort_burst('sa_idx', n, 5000000 + 100000 * n)) AS bursts FROM (VALUES (1), (4095), (4096), (4097), (8192)) v(n);
SELECT sift._test_f2_check('sa_idx') ~ '^parts=' AS consistent;
DROP TABLE sa;
DROP FUNCTION spec_abort_burst(regclass, int4, int8);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
