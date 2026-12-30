\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
CREATE EXTENSION pg_sift_test CASCADE;
\ir test/common/sql/col/f2/derived.sql
SET sift.agg_force = on;
SET sift.test_limits = 'f2_granule_rows=128';
CREATE TABLE pairs(member int NOT NULL, grp int NOT NULL, PRIMARY KEY(member, grp));
INSERT INTO pairs SELECT i, i % 16 FROM generate_series(1, 64) i;
CREATE TABLE facts AS SELECT i % 64 + 1 member, date '2025-01-01' + i / 256 AS day,
    i % 7 kind, i % 19 amount, CASE WHEN i % 11 > 0 THEN (i % 9)::float8 END score,
    i % 13 = 0 deleted FROM generate_series(1, 4096) i;
VACUUM (FREEZE, ANALYZE) facts, pairs;
CREATE INDEX facts_col ON facts USING sift_col(member, day, kind, amount, score, deleted)
    WITH (key_order = 'day, member', preagg = 'off', track_changes = 'ctid');
CREATE INDEX facts_scope ON facts USING sift_scope(member, day)
    WITH (base = 'facts_col', pairs = 'pairs(member, grp) using pairs_pkey',
          dims = 'kind', measures = 'amount, score: [6, 8]') WHERE NOT deleted;
SELECT $$SELECT kind, count(*), sum(amount), sum(score), count(*) FILTER (WHERE score >= 6)
    FROM facts JOIN pairs USING (member) WHERE grp = 1 AND NOT deleted GROUP BY kind$$ AS q \gset
SELECT hot_packed_bytes > 0, cold_packed_bytes > 0, header_packed_bytes > 0
FROM sift._test_f2_scope_pack_stats(false);
SELECT l0_slices = 0, pg_temp.derived_uses(pg_temp.derived_plan(:'q'), 'facts_scope'),
    pg_temp.derived_same(:'q'), pg_temp.derived_clean('facts_scope')
FROM sift.scope_stats('facts_scope');
SELECT $$SELECT date_trunc('year', day), count(*), sum(amount), sum(score)
    FROM facts JOIN pairs USING (member) WHERE grp = 1 AND NOT deleted GROUP BY 1$$ AS y \gset
SELECT pg_temp.derived_same(:'y');
DELETE FROM facts WHERE member = 1 AND amount = 3;
SELECT pg_temp.derived_same(:'q'), pg_temp.derived_same(:'y');
DROP TABLE facts, pairs CASCADE;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
