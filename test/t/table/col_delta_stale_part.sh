#!/usr/bin/env bash
# tap: pooled
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# A transaction updates a column no index holds, which stages a column delta for a row of a part; another session rewrites that part (VACUUM of rows deleted before the
# transaction began) before the transaction commits. The commit finds the staged delta on a part that is gone and looks the row up in the part that replaced it: it must
# neither take the stack of the backend (the lookup flushed the stage it was flushing) nor lose the update.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 5
CONF="autovacuum = off
sift.async_maintenance = off"
[[ -z ${SIFT_TESTING:-} ]] || CONF+=$'\nsift.test_create_format1 = off'
node_init sp 97 "$CONF"
node_start sp || bail "start failed"
D=$(dir sp)
sql sp "CREATE EXTENSION pg_sift" \
	"CREATE TABLE cd (id bigint, a bigint, b text, c text, d text, e text) USING sift_table" \
	"INSERT INTO cd SELECT g, g, repeat('b', 40), repeat('c', 40), repeat('d', 40), repeat('e', 40) FROM generate_series(1, 6000) g" \
	"DELETE FROM cd WHERE id % 10 >= 3" >/dev/null || bail "setup failed"

before_parts=$(sql sp "SELECT string_agg(part_id || ':' || part_gen, ',' ORDER BY part_id) FROM sift.parts('cd')")
[[ -n $before_parts ]] || bail "expected parts before writer staged update"

sess_open sp writer
sess_say writer '\set ON_ERROR_STOP on'
sess_say writer "SET application_name = 'stale_writer'; BEGIN; UPDATE cd SET b = b || 'x' WHERE id IN (10, 2500, 5000); \\echo staged"
wait_for "grep -qx staged '$D/writer.out'" 30 || bail "the writer did not stage its update"
[[ $(sql sp "SELECT count(*) FROM pg_stat_activity WHERE application_name = 'stale_writer' AND state = 'idle in transaction'") == 1 ]] || bail "stale_writer is not idle in transaction"

sql sp "VACUUM cd" >/dev/null || bail "VACUUM cd failed"
after_parts=$(sql sp "SELECT string_agg(part_id || ':' || part_gen, ',' ORDER BY part_id) FROM sift.parts('cd')")
[[ -n $after_parts && $after_parts != "$before_parts" ]] || bail "VACUUM did not replace parts ($before_parts -> $after_parts)"

sess_say writer "COMMIT; \\echo committed"
wait_for "grep -qx committed '$D/writer.out'" 30
rc=$?
sess_close writer
out=$(cat "$D/writer.out") check "the commit of the writer ends" test "$rc" -eq 0
check "the server stayed up" test "$(sql sp "SELECT 1")" == 1
check "the three updated rows are in the table" test "$(sql sp "SELECT count(*) FROM cd WHERE right(b, 1) = 'x'")" == 3
check "no other row changed" test "$(sql sp "SELECT count(*) FROM cd")" == 1800
check "sift.check finds nothing" test "$(sql sp "SELECT count(*) FROM sift.check('cd'::regclass)")" == 0
finish
