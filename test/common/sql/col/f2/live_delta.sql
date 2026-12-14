CREATE TABLE facts (id int PRIMARY KEY, grp int, v int, tag int, extra int) WITH (autovacuum_enabled = false);
CREATE INDEX facts_col ON facts USING sift_col (id, grp, v, tag, extra) WITH (key_order = 'id', track_changes = 'id');
SELECT sift._test_f2_split_many('facts_col', 1, NULL, 2, 1024) \g /dev/null
INSERT INTO facts SELECT i, i % 128, i, i % 8, 0 FROM generate_series(0, 3071) i;
SELECT sift._test_f2_stage_flush('facts_col') \g /dev/null
SELECT sift._test_f2_slab_flush('facts_col', part_id, key_lo) FROM sift._test_f2_partitions('facts_col') \g /dev/null
ANALYZE facts;
CREATE INDEX facts_range ON facts USING sift_preagg (id, grp) INCLUDE (v)
 WITH (base = 'facts_col', refresh = 'manual', measures = 'sum(v)', granularity = :'grain');
BEGIN;
UPDATE facts SET v = -v WHERE id = 2405;
SELECT pg_temp.coverage('historical', 'SELECT grp, sum(v) FROM facts WHERE id < 1024 GROUP BY grp');
ROLLBACK;
DROP INDEX facts_range;
CREATE INDEX facts_subset ON facts USING sift_preagg (grp) INCLUDE (v)
 WITH (base = 'facts_col', refresh = 'manual', measures = 'count(*), sum(v)', granularity = :'grain') WHERE tag < 4;
BEGIN;
UPDATE facts SET tag = 7 - tag WHERE id IN (2400, 2407);
SELECT pg_temp.coverage('membership', 'SELECT grp, count(*), sum(v) FROM facts WHERE tag < 4 GROUP BY grp');
ROLLBACK;
DROP INDEX facts_subset;
CREATE INDEX facts_pa ON facts USING sift_preagg (grp) INCLUDE (v, tag)
 WITH (base = 'facts_col', refresh = 'manual', measures = 'count(*), sum(v), avg(v), min(v), max(v), count(DISTINCT tag)', granularity = :'grain');
UPDATE facts SET extra = 1 WHERE id = 2400;
SELECT :'grain', (SELECT count(*) FROM sift._test_f2_partitions('facts_col')),
	EXISTS (SELECT FROM sift.col_extents('facts_col') WHERE what = 'col_delta');
SELECT pg_temp.coverage('unrelated', :'q');
UPDATE facts SET v = 9999, grp = 500 WHERE id = 2401;
SELECT pg_temp.coverage('tracked', :'q');
BEGIN;
UPDATE facts SET v = -v WHERE id BETWEEN 2500 AND 2648;
SET work_mem = '64kB';
SELECT pg_temp.coverage('memory', :'q');
ROLLBACK;
SELECT pg_temp.coverage('filtered', 'SELECT grp, sum(v) FROM facts WHERE grp = 500 GROUP BY grp');
UPDATE facts SET v = NULL WHERE id = 2401;
SELECT pg_temp.coverage('null', :'q');
UPDATE facts SET v = 55 WHERE id = 2401;
BEGIN;
UPDATE facts SET v = 11 WHERE id = 2402;
ROLLBACK;
SELECT pg_temp.coverage('rollback', :'q');
BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT pg_temp.derived_same(:'q');
SELECT dblink_exec('writer', 'UPDATE live_delta.facts SET v = 555 WHERE id = 2403') \g /dev/null
SELECT pg_temp.coverage('old snapshot', :'q');
COMMIT;
SELECT pg_temp.coverage('new snapshot', :'q');
DELETE FROM facts WHERE id = 2401;
SELECT pg_temp.coverage('remapped delete', :'q');
SELECT pg_temp.coverage('duplicate', 'SELECT grp, count(DISTINCT tag) FROM facts GROUP BY grp');
BEGIN;
INSERT INTO facts VALUES (3100, 0, 10, 1, 0);
SELECT pg_temp.coverage('own insert', :'q');
COMMIT;
SELECT pg_temp.coverage('residual', :'q');
DELETE FROM facts WHERE id = 3071;
SELECT pg_temp.coverage('extreme', :'q');
UPDATE facts SET v = -v WHERE id BETWEEN 2500 AND 2660;
SELECT pg_temp.coverage('limit', 'SELECT grp, sum(v) FROM facts GROUP BY grp');
DROP TABLE facts;
CREATE TABLE facts (id int PRIMARY KEY, grp int, v int) WITH (autovacuum_enabled = false);
INSERT INTO facts SELECT i, i % 4, i FROM generate_series(0, 4095) i;
CREATE INDEX facts_col ON facts USING sift_col (id, grp, v) WITH (key_order = 'id', track_changes = 'id');
VACUUM (FREEZE, ANALYZE) facts;
DELETE FROM facts WHERE id = 50;
VACUUM facts;
CREATE INDEX facts_pa ON facts USING sift_preagg (grp) INCLUDE (v)
 WITH (base = 'facts_col', refresh = 'manual', measures = 'count(*), sum(v), avg(v), min(v), max(v)', granularity = :'grain');
SELECT pg_temp.coverage('baseline', :'q');
DELETE FROM facts WHERE id = 120;
VACUUM facts;
SELECT pg_temp.coverage('settled', :'q');
DROP TABLE facts;
