SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT :'shape', :'edit', NOT busy, wal <= 24576 FROM pg_temp.refresh('totals', 10, 0);
SELECT :'shape', :'edit', CASE WHEN :zero THEN base_granules_decoded = 0 AND payload_bytes_written = 0
    ELSE base_granules_decoded <= 1 AND payload_bytes_written BETWEEN 1 AND 8192 END
FROM sift._test_f2_preagg_refresh_stats();
SELECT :'shape', :'edit', steps < 10 FROM pg_temp.settle('totals');
SELECT :'shape', :'edit', pg_temp.derived_same(:'q'), pg_temp.derived_clean('totals');
