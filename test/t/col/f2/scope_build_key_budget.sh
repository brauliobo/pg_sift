#!/usr/bin/env bash
# The memory of a scope summary build does not follow its keys (Format 2.0): a serial CREATE INDEX of a sift_col scope at
# maintenance_work_mem = 1MB over 5,000 and 20,000 distinct scope keys, one fact row each, on 64-row granules.
# Both builds spill and their tracked peaks grow by at most a quarter over 4x the keys.
# The summary holds every key with the rows PostgreSQL counts, a per-key aggregate matches PostgreSQL (0 EXCEPT ALL diffs both
# ways), and sift.check(idx, true) = 0. A rebuild with two workers stays serial while a participant's builder cannot hold the state of
# all 20,000 keys (128MB) and is parallel when it can (1GB).
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

SIZES=(5000 20000)

plan 10
node_init kb 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_maintenance_workers = 0
max_parallel_workers_per_gather = 0"
node_start kb || bail "start failed"
sql kb "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

# n keys: entity e belongs to scope key e alone, and fact i to entity 1 + (i * 7919) % n (a permutation: the keys of a granule are scattered)
load() {
	local n=$1
	sql kb "CREATE TABLE pairs_$n (entity_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (entity_id, group_id)) WITH (autovacuum_enabled = false)" \
		"INSERT INTO pairs_$n SELECT e, e FROM generate_series(1, $n) e" \
		"CREATE TABLE facts_$n (id int PRIMARY KEY, entity_id int NOT NULL, event_date timestamptz NOT NULL, val int NOT NULL) WITH (autovacuum_enabled = false)" \
		"INSERT INTO facts_$n SELECT i, 1 + (i * 7919) % $n, timestamptz '2024-01-01 00:00:00+00' + (i % 365) * interval '1 day', i % 97 FROM generate_series(1, $n) i" \
		"VACUUM (FREEZE, ANALYZE) pairs_$n, facts_$n" >/dev/null
}

# "peak budget runs" of the serial build of the index of n keys
build() {
	local n=$1 mem=$2
	shift 2
	sql kb "SET maintenance_work_mem = '$mem'" "SET sift.test_limits = 'scope_build_mem_min=524288,f2_granule_rows=64'" "$@" \
		"SELECT count(*) FROM sift._test_mem_highwater(true)" \
		"CREATE INDEX facts_${n}_idx ON facts_$n USING sift_col (id, entity_id, event_date, val) WITH (key_order = 'id', scope = 'group_id: entity_id -> pairs_$n(entity_id, group_id)')" \
		"SELECT peak || ' ' || budget || ' ' || runs FROM sift._test_mem_highwater(false), sift._test_f2_scope_build_stats(false) WHERE scope = 'scope_build'" | tail -1
}

# "keys diffs": the keys of the summary, and its (key, rows) against PostgreSQL's plus a per-key aggregate with and without sift, both ways
parity() {
	local n=$1
	sql kb "SET TimeZone = 'UTC'" \
		"CREATE TEMP TABLE gt AS SELECT g.group_id AS scope_key, count(*) AS rows FROM facts_$n f JOIN pairs_$n g ON g.entity_id = f.entity_id GROUP BY 1" \
		"CREATE TEMP TABLE sk AS SELECT scope_key, rows FROM sift._test_f2_scope_keys('facts_${n}_idx', 0)" \
		"SET sift.enable_agg = on" \
		"CREATE TEMP TABLE qa AS SELECT g.group_id, count(*) AS c, sum(f.val) AS s, max(f.event_date) AS m FROM facts_$n f JOIN pairs_$n g ON g.entity_id = f.entity_id WHERE g.group_id % 1000 = 7 GROUP BY 1" \
		"SET sift.enable_agg = off" "SET sift.enable_col_scan = off" \
		"CREATE TEMP TABLE qb AS SELECT g.group_id, count(*) AS c, sum(f.val) AS s, max(f.event_date) AS m FROM facts_$n f JOIN pairs_$n g ON g.entity_id = f.entity_id WHERE g.group_id % 1000 = 7 GROUP BY 1" \
		"SELECT (SELECT count(*) FROM sk) || ' ' ||
			((SELECT count(*) FROM (SELECT * FROM sk EXCEPT ALL SELECT * FROM gt) a) + (SELECT count(*) FROM (SELECT * FROM gt EXCEPT ALL SELECT * FROM sk) b)
			 + (SELECT count(*) FROM (SELECT * FROM qa EXCEPT ALL SELECT * FROM qb) c) + (SELECT count(*) FROM (SELECT * FROM qb EXCEPT ALL SELECT * FROM qa) d)
			 + (SELECT CASE WHEN count(*) = $n / 1000 THEN 0 ELSE 1 END FROM qa))" | tail -1
}

declare -A peak budget runs keys diffs chk
for n in "${SIZES[@]}"; do
	load "$n" || bail "fixture of $n keys failed"
	build_out=$(build "$n" 1MB) || bail "CREATE INDEX of $n keys failed"
	read -r peak[$n] budget[$n] runs[$n] <<<"$build_out"
	read -r keys[$n] diffs[$n] <<<"$(parity "$n")" || bail "parity of $n keys failed"
	chk[$n]=$(sql kb "SELECT count(*) FROM sift.check('facts_${n}_idx', true)")
	diag "keys=$n peak=${peak[$n]} budget=${budget[$n]} runs=${runs[$n]} summary_keys=${keys[$n]} diffs=${diffs[$n]} check=${chk[$n]}"
done

lo=${SIZES[0]} hi=${SIZES[1]}
for n in "${SIZES[@]}"; do
	check "$n keys: ${runs[$n]} runs and peak ${peak[$n]} B within budget ${budget[$n]} B plus $SCOPE_BUILD_SLACK B" \
		test "${runs[$n]}" -gt 0 -a "${peak[$n]}" -gt 0 -a "${peak[$n]}" -le $((budget[$n] + SCOPE_BUILD_SLACK))
	check "$n keys: the summary holds every key with PostgreSQL's rows, and a per-key aggregate matches (keys=${keys[$n]} diffs=${diffs[$n]} check=${chk[$n]})" \
		test "${keys[$n]}" = "$n" -a "${diffs[$n]}" = 0 -a "${chk[$n]}" = 0
done
check "the budget is the same at both sizes (${budget[$lo]} = ${budget[$hi]})" test "${budget[$lo]}" = "${budget[$hi]}"
check "4x the keys moves the peak by at most a quarter (${peak[$lo]} -> ${peak[$hi]} B)" test $((peak[$hi] * 4)) -le $((peak[$lo] * 5))
rebuild_workers() { sql kb "SET max_parallel_maintenance_workers = 2" "SET maintenance_work_mem = '$1'" "SELECT sift._test_f2_scope_rebuild('facts_${hi}_idx')" | tail -1; }
narrow=$(rebuild_workers 128MB) wide=$(rebuild_workers 1GB)
check "$hi keys: a rebuild is serial while a participant cannot hold every key (128MB: $narrow workers, 1GB: $wide)" \
	test "$narrow" = 0 -a "$wide" = 2

load 512 || bail "pressure fixture failed"
reservation=$((32 * 1024 * 1024))
[[ $(sql kb "SELECT sift._test_shm_reserve(0, $reservation)") == t ]] || bail "shared memory reservation failed"
for headroom in 4096 32; do
	cap="((sift._test_shm_total() + 1023) / 1024 + $headroom)::text"
	pressure=$(build 512 32MB "SELECT set_config('sift.max_server_memory_usage', $cap, false)") || bail "pressure build failed"
	read -r used limit written <<<"$pressure"
	check "512 keys, $headroom KiB of server headroom: peak $used/$limit B, zero runs ($written)" \
		test "$used" -gt 65536 -a "$used" -lt "$((limit / 2))" -a "$written" -eq 0
	sql kb "DROP INDEX facts_512_idx" >/dev/null || bail "could not drop pressure index"
done
sql kb "SELECT sift._test_shm_release(0, $reservation)" >/dev/null || bail "shared memory release failed"
check "the server log has no TRAP/PANIC/signal crash" test "$(node_log kb | grep -cE 'TRAP|PANIC|terminated by signal')" -eq 0

finish
