VACUUM (FREEZE, ANALYZE) items;
SELECT sift._test_f2_preagg_refresh_stats(true) \g /dev/null
SELECT sift.maintain('items_pa') \g /dev/null
SELECT :n, 'one granule', base_granules_decoded <= 1, base_rows_rescanned <= 128
FROM sift._test_f2_preagg_refresh_stats() CROSS JOIN sift._test_f2_preagg_dir_stats();
SELECT :n, 'current', pg_temp.derived_same(:'q'), pg_temp.derived_same(:'q_key'), pg_temp.derived_clean('items_pa');
