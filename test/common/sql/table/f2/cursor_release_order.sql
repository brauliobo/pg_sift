SET sift.format_version = :'fmt';
CREATE TABLE ro(bucket int, id int) PARTITION BY LIST (bucket);
SELECT format('CREATE TABLE ro_%s PARTITION OF ro FOR VALUES IN (%s) USING sift_table', i, i)
FROM generate_series(1, 16) i \gexec
CREATE TABLE ro_heap AS SELECT i AS bucket, g AS id FROM generate_series(1, 16) i, generate_series(1, 128) g;
INSERT INTO ro SELECT * FROM ro_heap;
VACUUM (FREEZE, ANALYZE) ro;
SELECT count(*) AS partitions_in_format FROM pg_partition_tree('ro') t CROSS JOIN LATERAL sift.status(t.relid)
WHERE t.isleaf AND format_major || '.' || format_minor = :'fmt';
CREATE VIEW ro_watched(ord, rel) AS VALUES
	(1, 'ro_1'::regclass), (2, 'ro_2'::regclass), (9, 'ro_9'::regclass), (10, 'ro_10'::regclass), (11, 'ro_11'::regclass);
BEGIN;
SET LOCAL sift.enable_scan = off;
SET LOCAL sift.enable_agg = off;
SELECT format('DECLARE c%s SCROLL CURSOR FOR SELECT id FROM ro_%s', i, i), format('MOVE NEXT IN c%s', i)
FROM generate_series(1, 10) i \gexec
SAVEPOINT tail;
DECLARE rest CURSOR FOR SELECT id FROM ro WHERE bucket > 10;
MOVE ALL IN rest;
ROLLBACK TO tail;
SELECT sift._test_f2_scopes(rel, 0, 0) IS NOT NULL AS published FROM ro_watched;
SELECT count(sift._test_f2_reclaim(rel)) FROM ro_watched;
SELECT string_agg((struct_pending_blocks > 0)::int::text, '' ORDER BY ord) AS wide_protects_all
FROM ro_watched CROSS JOIN LATERAL sift.status(rel);
CLOSE c1;
CLOSE c3;
SAVEPOINT undo;
SELECT count(*) FROM ro_1 WHERE 1 / (id - 64) <> 7;
ROLLBACK TO undo;
SELECT count(sift._test_f2_reclaim(rel)) FROM ro_watched;
SELECT string_agg((struct_pending_blocks > 0)::int::text, '' ORDER BY ord) AS holes_keep_all
FROM ro_watched CROSS JOIN LATERAL sift.status(rel);
CLOSE c10;
FETCH FIRST IN c9;
FETCH LAST IN c9;
FETCH ABSOLUTE 64 IN c2;
SELECT count(sift._test_f2_reclaim(rel)) FROM ro_watched;
SELECT string_agg((struct_pending_blocks > 0)::int::text, '' ORDER BY ord) AS last_wide_reader_keeps_all
FROM ro_watched CROSS JOIN LATERAL sift.status(rel);
CLOSE c9;
SELECT count(sift._test_f2_reclaim(rel)) FROM ro_watched;
SELECT string_agg((struct_pending_blocks > 0)::int::text, '' ORDER BY ord) AS per_file_after_wide
FROM ro_watched CROSS JOIN LATERAL sift.status(rel);
CLOSE ALL;
COMMIT;
(SELECT bucket, count(*), sum(id) FROM ro GROUP BY bucket EXCEPT ALL SELECT bucket, count(*), sum(id) FROM ro_heap GROUP BY bucket)
UNION ALL
(SELECT bucket, count(*), sum(id) FROM ro_heap GROUP BY bucket EXCEPT ALL SELECT bucket, count(*), sum(id) FROM ro GROUP BY bucket);
DROP VIEW ro_watched;
DROP TABLE ro, ro_heap;
