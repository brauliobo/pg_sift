#!/usr/bin/env bash
# The extension lock and the content lock of Block 0 are taken in one order: Block 0 first (core/extlock.h). Bulk extents taken at the end of the file and given back at once beside metadata
# pages taken from the slabs: the queue of released extents and the slabs grow at the high-water mark, extending the file under Block 0 (sift_blk_new), while a bulk extent extends it
# too. The two once waited on each other in opposite orders, an LWLock wait no deadlock check sees: every client ends within its time, and the allocator checks clean after them.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

SECS=$(knob SIFT_BULK_ORDER_SECS 5 3)
plan 2
node_init bo 3 "autovacuum = off
sift.async_maintenance = off"
node_start bo || bail "start failed"
sql bo "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" "CREATE TABLE s (v int)" "SET sift.test_create_format1 = off" \
	"CREATE INDEX s_idx ON s USING sift_store_test (v)" "SELECT sift._test_f2_init('s_idx')" >/dev/null || bail "setup failed"
D=$(dir bo)
echo "SELECT sift._test_f2_bulk_extent('s_idx', 1 + (random() * 7)::int);" >"$D/bulk.sql"
echo "SELECT sift._test_f2_meta_alloc('s_idx');" >"$D/meta.sql"
run() {
	timeout $((SECS + 60)) pgbench -n -h "$(node_sock bo)" -p "$(port bo)" -U postgres -c 6 -j 4 -T "$SECS" -f "$D/bulk.sql@3" -f "$D/meta.sql@1" "$(node_db bo)" >"$D/run.log" 2>&1
	local rc=$?
	out=$(cat "$D/run.log")
	((rc == 0)) && ! grep -q "ERROR\|error:" <<<"$out"
}
check "6 clients take bulk extents and metadata pages for ${SECS}s and all end without error" run
out=$(sql bo "SELECT sift._test_f2_check('s_idx')" 2>&1)
check "the allocator checks clean after them" grep -q "^parts=0 " <<<"$out"
finish
