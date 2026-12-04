#!/usr/bin/env bash
# The Sift Aggregate of a Format 2.0 sift_col index and of a sift_table answers as PostgreSQL in every corner of memory and parallelism at once: work_mem of 64kB and 256kB (the hash
# tables, the distinct sets and the Top-N spill), debug_parallel_query = regress (every plan under a Gather that the plan hides), and parallel_leader_participation = off (the workers
# alone read the parts), each with two workers and the costs of parallelism at zero. Every query (a group per row, COUNT DISTINCT, FILTER, a Top-N, jsonb_each of a map, a CTE of two
# grains) is compared with the rows PostgreSQL gives with sift off, serial, at 256MB of work_mem; the node must be in the plan of each query in the serial run, the group per row
# must spill at 64kB, and the leaderless plan must launch workers under the node (sift.test_agg_par_min_rows = 0: the quick tables are parallel too).
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

ROWS=$(knob SIFT_SPILL_ROWS 60000 20000)
node_init spm 45 "autovacuum = off
max_worker_processes = 16
max_parallel_workers = 8"
node_start spm || bail "start failed"
sql spm "CREATE EXTENSION pg_sift" >/dev/null || bail "extension failed"
sql spm \
	"DO \$\$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END \$\$" \
	"CREATE TABLE fc (id int NOT NULL, k int, g int, v int, s text COLLATE \"C\", m jsonb) WITH (autovacuum_enabled = false)" \
	"INSERT INTO fc SELECT i, (i * 7919) % ($ROWS / 3), i % 11, CASE WHEN i % 97 = 0 THEN NULL ELSE i % 1000 END, 's' || (i % 4001),
		CASE WHEN i % 13 = 0 THEN NULL ELSE jsonb_build_object('a', i % 7, 'b', (i % 23) - 11) END FROM generate_series(1, $ROWS) i" \
	"CREATE INDEX fc_col ON fc USING sift_col (id, k, g, v, s, m) WITH (paths = 'm.* int8')" \
	"CREATE TABLE ft (id int NOT NULL, k int, g int, v int, s text COLLATE \"C\", m jsonb) USING sift_table WITH (autovacuum_enabled = false)" \
	"INSERT INTO ft SELECT * FROM fc" "VACUUM (FREEZE, ANALYZE) fc, ft" >/dev/null || bail "load failed"

QUERIES=(
	"SELECT k, count(*), sum(v), min(s) FROM @ GROUP BY k"
	"SELECT g, count(DISTINCT k), count(DISTINCT s), sum(v) FILTER (WHERE v > 500) FROM @ GROUP BY g"
	"SELECT id, k, v FROM @ ORDER BY v DESC NULLS LAST, id LIMIT 500"
	"SELECT x.key, count(*), sum(x.value::int8) FROM @, jsonb_each_text(@.m) x GROUP BY x.key"
	"WITH b AS (SELECT k, g, v FROM @ WHERE v IS NOT NULL) SELECT g, count(*), sum(v), count(DISTINCT k) FROM b GROUP BY g"
	"SELECT s, count(*) FROM @ WHERE g < 6 GROUP BY s HAVING count(*) > 1"
)
PAR=("SET sift.test_agg_par_min_rows = 0" "SET max_parallel_workers_per_gather = 2" "SET parallel_setup_cost = 0" "SET parallel_tuple_cost = 0" "SET min_parallel_table_scan_size = 0" "SET min_parallel_index_scan_size = 0")
CONFIGS=(
	"work_mem=64kB"
	"work_mem=256kB"
	"work_mem=64kB debug_parallel_query=regress"
	"work_mem=256kB parallel_leader_participation=off"
	"work_mem=64kB debug_parallel_query=regress parallel_leader_participation=off"
)
# digests REL SETTING...: the md5 of the sorted rows of every query over REL, one line each, in one session with the settings; nothing when a statement fails
digests() {
	local rel=$1 q out
	shift
	local -a stmts=("$@")
	for q in "${QUERIES[@]}"; do stmts+=("SELECT md5(coalesce(string_agg(r::text, '|' ORDER BY r::text), '')) FROM (${q//@/$rel}) r"); done
	out=$(sql spm "${stmts[@]}") && [[ $(grep -cE '^[0-9a-f]{32}$' <<<"$out")/$(wc -l <<<"$out" | tr -d ' ') == "${#QUERIES[@]}/${#QUERIES[@]}" ]] && echo "$out"
}
# idle REL: the numbers of the queries whose serial plan has no Sift node
idle() {
	local rel=$1 i
	for i in "${!QUERIES[@]}"; do
		sql spm "SET sift.agg_force = on" "SET max_parallel_workers_per_gather = 0" "EXPLAIN (COSTS OFF) ${QUERIES[i]//@/$rel}" | grep -q 'Custom Scan (Sift' || echo -n "$i "
	done
}

parallel_node() { grep -q 'Custom Scan (Sift' <<<"$1" && grep -qE 'Workers Launched: [1-9]' <<<"$1"; }
plan $((2 * (${#CONFIGS[@]} + 3)))
# a sift_table has no paths option: its jsonb_each (query 3) is PostgreSQL's
declare -A IDLE=([fc]='' [ft]='3 ')
for rel in fc ft; do
	want=$(digests "$rel" "SET sift.enable_agg = off" "SET work_mem = '256MB'" "SET max_parallel_workers_per_gather = 0") || bail "$rel: the answers of PostgreSQL failed"
	check "$rel: the node is in the plan of every query it can read (idle: ${IDLE[$rel]:-none})" test "$(idle "$rel")" == "${IDLE[$rel]}"
	for c in "${CONFIGS[@]}"; do
		sets=("SET sift.agg_force = on" "${PAR[@]}")
		for kv in $c; do sets+=("SET ${kv%%=*} = '${kv#*=}'"); done
		out=$(digests "$rel" "${sets[@]}")
		check "$rel under $c: every query answers as PostgreSQL" test "$out" == "$want"
	done
	out=$(sql spm "SET sift.agg_force = on" "${PAR[@]}" "SET parallel_leader_participation = off" "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ${QUERIES[0]//@/$rel}")
	check "$rel: the leaderless plan launches workers under the node" parallel_node "$out"
	out=$(sql spm "SET sift.agg_force = on" "SET max_parallel_workers_per_gather = 0" "SET work_mem = '64kB'" "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ${QUERIES[0]//@/$rel}")
	check "$rel: the group per row spills at 64kB of work_mem" grep -qE '[1-9][0-9]* spills? \(' <<<"$out"
done
finish
