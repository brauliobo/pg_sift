\ir lookup_batches.sql
\if :part
ALTER INDEX totals SET (granularity = 'part');
REINDEX INDEX totals;
\endif
SELECT :'shape', 'coverage', sum(granules) = :n FROM sift.parts('totals');
SELECT :'shape', 'settled', steps < 10 FROM pg_temp.settle('totals');
UPDATE links SET label = 'changed' WHERE id = 100;
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT :'shape', 'one mapping', NOT busy, wal <= 24576 FROM pg_temp.refresh('totals', 10, 0);
SELECT :'shape', 'bounded work', base_granules_decoded <= 1, payload_bytes_written BETWEEN 1 AND 8192
FROM sift._test_f2_preagg_refresh_stats();
SELECT :'shape', 'settled again', steps < 10 FROM pg_temp.settle('totals');
SELECT :'shape', 'integrity', pg_temp.derived_same(:'q'), pg_temp.derived_clean('totals');
DROP TABLE facts, links, entities;
DROP FUNCTION pg_temp.refresh(regclass, int, int);
