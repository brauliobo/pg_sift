#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }
[[ ${SIFT_FORMAT:-2} == 2 ]] || { echo '1..0 # SKIP Format 2 only'; exit 0; }

done_testing
node_init overlap 1 "autovacuum = off
sift.async_maintenance = off
full_page_writes = off
maintenance_work_mem = 4MB
sift.test_limits = 'f2_granule_rows=64'"
node_start overlap || bail "start failed"
sql overlap <<'SQL' || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_walinspect;
CREATE PROCEDURE add_batch(base int, batch int, target_level int, nrows int DEFAULT 64) LANGUAGE plpgsql AS $$
DECLARE
    gen bigint;
    flushed int;
BEGIN
    INSERT INTO facts SELECT i + base, md5(i || '/' || batch) FROM generate_series(1, nrows) i;
    COMMIT;
    PERFORM sift._test_f2_slab_flush('facts_col', 1, NULL);
    COMMIT;
    SELECT part_gen, level INTO STRICT gen, flushed FROM sift.parts('facts_col') ORDER BY part_gen DESC LIMIT 1;
    FOR tier IN flushed + 1..target_level LOOP
        SELECT new_gen INTO STRICT gen FROM sift._test_f2_compact('facts_col', 1, NULL, ARRAY[gen]) WHERE done;
        COMMIT;
    END LOOP;
END
$$;
SQL

measure() {
	sql overlap <<'SQL'
SET synchronous_commit = on;
CREATE TEMP TABLE before_parts AS SELECT * FROM sift._test_f2_parts('facts_col', 1, NULL);
SELECT calls FROM sift._test_f2_compact_stats(true) \gset
SELECT pg_current_wal_insert_lsn() AS start_lsn \gset
SELECT pg_current_xact_id(), sift._test_f2_compact_step('facts_col', 1, 2) AS step \gset
SELECT pg_current_wal_flush_lsn() AS end_lsn \gset
CREATE TEMP TABLE after_parts AS SELECT * FROM sift._test_f2_parts('facts_col', 1, NULL);
SELECT count(*), (SELECT bytes_out FROM sift._test_f2_compact_stats()),
       (SELECT coalesce(sum(record_length), 0) FROM pg_get_wal_records_info(:'start_lsn', :'end_lsn')
        WHERE resource_manager NOT IN ('Standby', 'XLOG')),
       count(*) FILTER (WHERE before_parts.key_lo > 20000),
       (SELECT count(*) FROM after_parts WHERE level = 1), :'step'
FROM before_parts LEFT JOIN after_parts USING (part_gen) WHERE after_parts.part_gen IS NULL;
SET sift.enable_scan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET enable_bitmapscan = off;
CREATE TEMP TABLE expected AS SELECT k, v FROM facts WHERE k >= 0;
RESET sift.enable_scan;
RESET enable_indexscan;
RESET enable_indexonlyscan;
SET enable_seqscan = off;
EXPLAIN (COSTS OFF) SELECT k, v FROM facts WHERE k >= 0;
WITH actual AS MATERIALIZED (SELECT k, v FROM facts WHERE k >= 0),
diff AS ((SELECT * FROM actual EXCEPT ALL SELECT * FROM expected)
         UNION ALL (SELECT * FROM expected EXCEPT ALL SELECT * FROM actual))
SELECT count(*) FROM diff;
SQL
}

index_plan='Index (Only )?Scan using facts_col'
for size in 8 48; do
	host_rows=$(( 2048 + 2048 * (size > 8) ))
	sql overlap <<SQL || bail "L1 fixture failed"
DROP TABLE IF EXISTS facts;
CREATE TABLE facts (k int NOT NULL, v text NOT NULL);
INSERT INTO facts
SELECT i, (SELECT string_agg(md5(i || '/' || j), '' ORDER BY j) FROM generate_series(1, 8) j)
FROM generate_series(1, $host_rows) i;
CREATE INDEX facts_col ON facts USING sift_col (k, v) WITH (key_order = 'k', return_columns = 'v');
CALL add_batch(10000, 0, 2);
CALL add_batch(0, 1, 1);
CALL add_batch(32, 2, 1);
CALL add_batch(10000, 3, 1);
CALL add_batch(10032, 4, 1);
SQL
	out=$(measure) || bail "L1 measurement failed"
	IFS='|' read -r parts bytes wal disjoint l1_after step <<<"$out"
	diag "L1 host_rows=$host_rows parts=$parts bytes=$bytes wal=$wal l1_after=$l1_after step=$step"
	check "L1 merges every level-1 part in one rewrite at $host_rows host rows" test "$parts|$l1_after" = '5|1'
	check "L1 WAL stays at the single-rewrite bound at $host_rows host rows" test "$wal" -gt 0 -a "$wal" -le 24000
	check "L1 reads the index rows at $host_rows host rows" grep -Eq "$index_plan" <<<"$out"
	check "L1 has zero bidirectional differences at $host_rows host rows" test "${out##*$'\n'}" = 0

	{
		echo 'DROP TABLE facts; CREATE TABLE facts (k int NOT NULL, v text NOT NULL);'
		echo "CREATE INDEX facts_col ON facts USING sift_col (k, v) WITH (key_order = 'k', return_columns = 'v');"
		for ((i = 0; i < 24; i++)); do echo "CALL add_batch($((i * 2)), $i, 2);"; done
		for ((i = 0; i < size; i++)); do echo "CALL add_batch($((21000 + i * 100)), $i, 2);"; done
	} | sql overlap || bail "L2 fixture failed"
	out=$(measure) || bail "L2 measurement failed"
	IFS='|' read -r parts bytes wal disjoint l1_after step <<<"$out"
	diag "L2 disjoint=$size parts=$parts bytes=$bytes wal=$wal disjoint_rewritten=$disjoint step=$step"
	check "L2 rewrites exactly the overlapping component beside $size disjoint parts" test "$parts|$disjoint" = '24|0'
	check "L2 WAL fits the write budget beside $size disjoint parts" \
		test "$wal" -gt 0 -a "$((wal * 10))" -le "$((bytes * 16 + 655360))"
	check "L2 reads the index rows beside $size disjoint parts" grep -Eq "$index_plan" <<<"$out"
	check "L2 has zero bidirectional differences beside $size disjoint parts" test "${out##*$'\n'}" = 0
	if ((size == 8)); then
		base_bytes=$bytes base_wal=$wal
	else
		check "L2 output bytes stay constant as the disjoint set grows" test "$bytes" -eq "$base_bytes"
		check "L2 WAL stays bounded as the disjoint set grows" test "$((wal * 10))" -le "$((base_wal * 12))"
	fi
done

{
	echo 'DROP TABLE facts; CREATE TABLE facts (k int NOT NULL, v text NOT NULL);'
	echo "CREATE INDEX facts_col ON facts USING sift_col (k, v) WITH (key_order = 'k', return_columns = 'v');"
	for ((i = 0; i < 3; i++)); do
		echo "CALL add_batch($((i * 10000)), $i, 2, 1024);"
		echo "CALL add_batch($((i * 10000 + 500)), $((i + 3)), 1);"
	done
} | sql overlap || bail "L1 singletons fixture failed"
out=$(measure) || bail "L1 singletons measurement failed"
IFS='|' read -r parts bytes wal disjoint l1_after step <<<"$out"
diag "L1 singletons parts=$parts bytes=$bytes wal=$wal l1_after=$l1_after step=$step"
check "L1 merges three disjoint singletons beside large hosts in one level-1 part" test "$parts|$l1_after" = '3|1'
check "L1 singletons read the index rows" grep -Eq "$index_plan" <<<"$out"
check "L1 singletons have zero bidirectional differences" test "${out##*$'\n'}" = 0

finish
