#!/usr/bin/env bash
# The limit of the shared memory pools (sift.shared_cache_kb, core/shm/budget.c) is the server's: no session or role raises it. Sessions that try a larger value keep
# every pool within its share of the server limit and the total within the limit, alone and side by side, and a pool one of them filled leaves the others their share.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

KB=8192
LIMIT=$((KB * 1024))
CHUNK=262144
SHARE=($((LIMIT * 42 / 100)) $((LIMIT * 42 / 100)) $((LIMIT * 16 / 100)))

plan 9
node_init p 0 "shared_preload_libraries = 'pg_sift'
sift.shared_cache_kb = $KB
autovacuum = off
sift.async_maintenance = off"
node_start p || bail "start failed"
sql p "CREATE EXTENSION pg_sift_test CASCADE" "CREATE ROLE big" >/dev/null || bail "setup failed"

out=$(sql p "SET sift.shared_cache_kb = 65536" 2>&1)
check "a session cannot set the limit" grep -q 'cannot be changed now' <<<"$out"
out=$(sql p "ALTER ROLE big SET sift.shared_cache_kb = 65536" 2>&1)
check "nor a role" grep -q 'cannot be changed now' <<<"$out"

used() { sql p "SELECT sift._test_shm_pool_used(0), sift._test_shm_pool_used(1), sift._test_shm_pool_used(2), sift._test_shm_total()"; }
# fill SETTING_KB POOL MAX: a session that tries SETTING_KB reserves CHUNK bytes in POOL until refused; prints the count
fill() {
	sql p "DO \$\$ BEGIN PERFORM set_config('sift.shared_cache_kb', '$1', false); EXCEPTION WHEN cant_change_runtime_param THEN NULL; END \$\$" \
		"SELECT count(*) FROM (SELECT g FROM generate_series(1, $3) g WHERE sift._test_shm_reserve($2, $CHUNK)) s" | tail -n 1
}
give() { (($2 > 0)) && sql p "SELECT sift._test_shm_release($1, $CHUNK) FROM generate_series(1, $2)" >/dev/null; true; }
within() { local u0 u1 u2 ut; IFS='|' read -r u0 u1 u2 ut <<<"$(used)"; diag "$1: used $u0 $u1 $u2 total $ut, shares ${SHARE[*]} limit $LIMIT"
	((u0 <= SHARE[0] && u1 <= SHARE[1] && u2 <= SHARE[2] && ut <= LIMIT)); }
BASE=$(used)

n1=$(fill 65536 1 128)
check "a session that tries 64 MB keeps col_dict within its share and the total within the limit" within "after $n1 col_dict chunks"
n0=$(fill "$KB" 0 1)
check "the manifest pool is not starved by col_dict" test "$n0" = 1
give 0 "$n0"; give 1 "$n1"

pids=()
for s in 1 2 3 4; do
	for pool in 0 1 2; do fill $((s % 2 ? KB : 65536)) "$pool" 128 >"$(dir p)/m.$s.$pool" & pids+=($!); done
done
wait "${pids[@]}"
check "sessions side by side, half trying 64 MB, keep every pool within its share and the total within the limit" within "mixed"
for pool in 0 1 2; do
	n=$(cat "$(dir p)"/m.*."$pool" | awk '{s += $1} END {print s + 0}')
	check "pool $pool: the sessions took its share, to a chunk" test $((SHARE[pool] - n * CHUNK)) -lt $((CHUNK + $(cut -d'|' -f$((pool + 1)) <<<"$BASE")))
	give "$pool" "$n"
done
check "release balances admission" test "$(used)" = "$BASE"
finish
