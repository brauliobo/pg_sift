\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=128';
CREATE TABLE pairs(member int NOT NULL, grp int NOT NULL, PRIMARY KEY(member, grp));
INSERT INTO pairs SELECT i, i % 4 FROM generate_series(1, 256) i;
CREATE TABLE facts WITH (parallel_workers = 4) AS
SELECT i % 256 + 1 member, date '2025-01-01' + i / 128 AS day,
    i % 7 kind, i % 19 amount, (i % 9)::float8 score
FROM generate_series(1, 4096) i;
VACUUM (FREEZE, ANALYZE) facts, pairs;
SET max_parallel_maintenance_workers = 0;
CREATE INDEX facts_col ON facts USING sift_col(member, day, kind, amount, score)
    WITH (key_order = 'day, member', preagg = 'off', track_changes = 'ctid');
CREATE INDEX facts_scope_ser ON facts USING sift_scope(member, day)
    WITH (base = 'facts_col', pairs = 'pairs(member, grp) using pairs_pkey',
          dims = 'kind', measures = 'amount, score');
SET max_parallel_maintenance_workers = 4;
CREATE INDEX facts_scope_par ON facts USING sift_scope(member, day)
    WITH (base = 'facts_col', pairs = 'pairs(member, grp) using pairs_pkey',
          dims = 'kind', measures = 'amount, score');
SELECT ser.nkeys = 4, ser.l1_nodes = 4, par.nkeys = 4, par.l1_nodes = ser.l1_nodes,
    par.bytes <= (ser.bytes * 11) / 10
FROM sift.scope_stats('facts_scope_ser') ser,
     sift.scope_stats('facts_scope_par') par;
SELECT $$SELECT kind, count(*), sum(amount), sum(score)
    FROM facts JOIN pairs USING (member) WHERE grp = 1 GROUP BY kind$$ AS q \gset
SELECT pg_temp.derived_same(:'q'), pg_temp.derived_clean('facts_scope_par');
DELETE FROM facts WHERE member = 1 AND amount = 3;
SELECT pg_temp.derived_same(:'q');
DROP TABLE facts, pairs CASCADE;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
