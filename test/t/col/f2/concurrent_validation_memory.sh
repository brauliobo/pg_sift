#!/usr/bin/env bash
# A multi-index REINDEX CONCURRENTLY keeps a small context per index from its build to its validation, and frees it when that validation ends: the memory the command
# holds for its validations grows by at most one small context per index, never by a per-index bitmap of the heap's visibility map.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ ${SIFT_FORMAT:-2} != 1 && -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs Format 2 and pg_sift_test'; exit 0; }
ROWS=$(knob SIFT_VALIDATION_MEMORY_ROWS 20480 18432)
PER_INDEX=2048
plan 6
node_init vmem 0 "autovacuum = off
max_parallel_maintenance_workers = 0"
node_start vmem || bail "start"
D=$(dir vmem)

# One row per heap page: a visibility-map bitmap of four is ROWS / 8 bytes, more than PER_INDEX. What a build keeps does not depend on the heap, so one stays small.
sql vmem <<SQL >/dev/null || bail "fixtures"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE one (id int, a int, b int, c int, d int, pad text) WITH (fillfactor = 10);
ALTER TABLE one ALTER COLUMN pad SET STORAGE PLAIN;
CREATE TABLE four (LIKE one INCLUDING STORAGE) WITH (fillfactor = 10);
INSERT INTO four SELECT i, i % 7, i % 11, i % 13, i % 17, repeat('x', 400) FROM generate_series(1, $ROWS) i;
INSERT INTO one SELECT * FROM four WHERE id <= 1024;
VACUUM (FREEZE, ANALYZE) one, four;
CREATE INDEX one_a ON one USING sift_col (id, a) WITH (key_order = 'id');
CREATE INDEX four_a ON four USING sift_col (id, a) WITH (key_order = 'id');
CREATE INDEX four_b ON four USING sift_col (id, b) WITH (key_order = 'id');
CREATE INDEX four_c ON four USING sift_col (id, c) WITH (key_order = 'id');
CREATE INDEX four_d ON four USING sift_col (id, d) WITH (key_order = 'id');
SQL

blocks=$(sql vmem "SELECT pg_relation_size('four') / current_setting('block_size')::int") || bail "heap size"
check "each index's visibility-map bitmap ($blocks blocks / 8) is larger than the per-index allowance ($PER_INDEX bytes)" test "$((blocks / 8))" -gt "$PER_INDEX"

reindex() {
	sql vmem "SET client_min_messages = debug1" "SELECT count(*) FROM sift._test_mem_highwater(true)" \
		"UPDATE $1 SET a = a + 1 WHERE id % 64 = 0" "REINDEX TABLE CONCURRENTLY $1" \
		"SELECT 'PEAK|' || peak FROM sift._test_mem_highwater() WHERE scope = 'concurrent validation'" >"$D/$1.out" 2>&1 || bail "REINDEX $1: $(tail -20 "$D/$1.out")"
}

reindex one
reindex four
peak_one=$(sed -n 's/^PEAK|//p' "$D/one.out")
peak_four=$(sed -n 's/^PEAK|//p' "$D/four.out")
validated_one=$(grep -c 'sift concurrent validation:' "$D/one.out")
validated_four=$(grep -c 'sift concurrent validation:' "$D/four.out")
diag "heap_blocks=$blocks peak_one=$peak_one peak_four=$peak_four"
check "the one-index REINDEX validates its sift index" test "$validated_one" -eq 1
check "the four-index REINDEX validates every sift index" test "$validated_four" -eq 4
check "the validations measure what the command holds for them" test "${peak_one:-0}" -gt 0 -a "${peak_four:-0}" -gt 0
check "three more indexes add at most $PER_INDEX bytes each to the peak ($peak_one -> $peak_four)" \
	test "${peak_four:-0}" -le "$((${peak_one:-0} + 3 * PER_INDEX))"
out=$(sql vmem "SELECT count(*) FROM sift.check('four_a', true)" "SELECT count(*) FROM sift.check('four_d', true)")
check "the rebuilt indexes pass sift.check" test "$out" = $'0\n0'
finish
