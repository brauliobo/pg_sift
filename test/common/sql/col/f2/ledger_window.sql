INSERT INTO facts
SELECT p * 1000 + i, p * 1000 + i, i % 4, i
FROM generate_series(:first, :last) p CROSS JOIN generate_series(1, 256) i;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) facts;
SELECT count(*) FROM sift._test_f2_partitions('base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('base') p
CROSS JOIN LATERAL sift._test_f2_compact('base', p.part_id, p.key_lo,
  ARRAY(SELECT part_gen FROM sift._test_f2_parts('base', p.part_id, p.key_lo) WHERE level = 0)) c WHERE p.l0_parts > 0 AND c.done \g /dev/null
SELECT 'fixture', sum(nparts - l0_parts), sum(total_rows) FROM sift._test_f2_partitions('base');
CREATE INDEX summary ON facts USING sift_preagg (kind) INCLUDE (amount)
WITH (granularity = 'granule', refresh = 'manual') WHERE k >= 1000 AND k < 2000;
\set q 'SELECT kind, sum(amount) FROM facts WHERE k >= 1000 AND k < 2000 GROUP BY kind'
SELECT * FROM pg_temp.ledger_work() \g /dev/null
SELECT pg_temp.derived_uses(pg_temp.derived_plan(:'q'), 'summary');
SELECT pages BETWEEN 2 AND 6, records BETWEEN 1 AND 21 FROM pg_temp.ledger_work();
SELECT pg_temp.derived_same(:'q');
SELECT pg_temp.derived_clean('summary');
DROP INDEX summary;
