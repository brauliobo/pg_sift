#!/usr/bin/env bash
# The fixed arenas of the shared caches (the ring of parsed dictionaries and the leaf statistics, core/shm/arena.c) are charged for the pages they touch, not for their whole share, and give
# pages back when sift.shared_cache_kb is lowered by a reload: the total stays within the lowered limit and the other pools still admit. A raise lets the ring grow again.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

NKEYS=1024
CHUNK=262144
DICT_SHARE=$((16384 * 1024 * 42 / 100))
LEAF_SHARE=$((16384 * 1024 * 16 / 100))

plan 11
node_init p 0 "shared_preload_libraries = 'pg_sift'
sift.shared_cache_kb = 16384
autovacuum = off
sift.async_maintenance = off"
node_start p || bail "start failed"
sql p "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE FUNCTION public.hammer(kind text, n int8, nkeys int4, max_ms int4, OUT ops int8, OUT found int8, OUT us int8, OUT longest_us int8)
		AS '\$libdir/pg_sift', 'sift_test_shm_caches_hammer' LANGUAGE C STRICT" >/dev/null || bail "setup failed"

fill() { sql p "SELECT ops FROM hammer('prepare', 0, $NKEYS, 0)" >/dev/null; }
used() { sql p "SELECT sift._test_shm_pool_used($1)"; }
held() { sql p "SELECT coalesce(sum(used_bytes), 0) FROM sift.shared_memory() WHERE name = '$1'"; }
state() { sql p "SELECT string_agg(pool || '=' || used_bytes || '/' || limit_bytes, ' ' ORDER BY pool) || ' total=' || sift._test_shm_total() FROM sift.shared_memory_pools()"; }
limit() {
	sql p "ALTER SYSTEM SET sift.shared_cache_kb = $1" "SELECT pg_reload_conf()" >/dev/null
	wait_for "[[ \$(sql p \"LOAD 'pg_sift'\" \"SHOW sift.shared_cache_kb\") == $(($1 / 1024))MB ]]" 30 || bail "the reload of the limit did not reach new sessions"
}
reserve() { [[ $(sql p "SELECT sift._test_shm_reserve($1, $2)") == t ]]; }
within() { local t; t=$(sql p "SELECT sift._test_shm_total()"); diag "$(state)"; ((t <= $1)); }

fill
d=$(used 1) r=$(held sift_col_dict_ring) l=$(used 2) s=$(held sift_col_leaf_stats)
diag "filled: the ring holds $r, the leaf arena $s: $(state)"
check "the dictionary ring is charged for the pages it touched, not its share" test "$r" -gt 0 -a "$d" -le $((r + 2 * 65536)) -a "$d" -lt $((DICT_SHARE / 2))
check "the leaf arena too (its directory takes 5 steps)" test "$s" -gt 0 -a "$l" -le $((s + 6 * 65536)) -a "$l" -lt "$LEAF_SHARE"

# writes of the statistics and dictionaries of many more relations than the rings hold: each ring evicts and wraps, past half its share and within it
evictions() { sql p "SELECT evictions FROM sift.shared_memory_pools() WHERE pool = '$1'"; }
churn() {
	local before
	before=$(evictions "$2")
	sql p "SELECT ops FROM hammer('$1', $3, $4, 0)" >/dev/null
	diag "$2 after $1: $(sql p "SELECT 'peak ' || peak_bytes || '/' || limit_bytes || ', evictions ' || evictions - $before FROM sift.shared_memory_pools() WHERE pool = '$2'")"
	[[ $(sql p "SELECT evictions > $before AND peak_bytes * 2 > limit_bytes AND peak_bytes <= limit_bytes FROM sift.shared_memory_pools() WHERE pool = '$2'") == t ]]
}
check "leaf statistics of 200000 relations wrap the leaf ring within its share" churn leaf_write col_leaf 400000 200000
# each record holds the 2048 bytes of the strings of the hammer dictionary: the writes are four times the share
DICT_LIMIT=$(sql p "SELECT limit_bytes FROM sift.shared_memory_pools() WHERE pool = 'col_dict'")
check "dictionaries of four times its share wrap the dictionary ring within it" churn dict_churn col_dict $((4 * DICT_LIMIT / 2048)) $NKEYS

for _ in 1 2 3 4; do reserve 0 $CHUNK || bail "the manifest pool refused a chunk at 16 MB"; done
limit 4096
check "after the limit is lowered to 4 MB, col_leaf admits" reserve 2 65536
check "and the manifest pool" reserve 0 $CHUNK
check "the total is within the lowered limit" within $((4096 * 1024))
fill
check "dictionaries written at the lowered limit keep the total within it" within $((4096 * 1024))
check "and the ring within the share of col_dict" test "$(used 1)" -le $((4096 * 1024 * 42 / 100))
sql p "SELECT sift._test_shm_release(0, $CHUNK) FROM generate_series(1, 5)" "SELECT sift._test_shm_release(2, 65536)" >/dev/null

low=$(used 1)
limit 16384
sql p "SELECT ops FROM hammer('dict_write', $((NKEYS * 4)), $NKEYS, 0)" >/dev/null
check "after a raise the ring grows again" test "$(used 1)" -gt "$low"
check "within the limit" within $((16384 * 1024))
finish
