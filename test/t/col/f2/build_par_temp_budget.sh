#!/usr/bin/env bash
# A parallel CREATE INDEX that summarizes two scopes with its parts under a tight maintenance_work_mem keeps its temporary files bounded: the scope
# builders reconstruct evicted day cubes from their level-1 nodes and spill month cubes only when those nodes omit dimensions. The objects of a scope
# are deleted once its summary is joined, and the entity-month runs are merged as they pile up. The peak of base/pgsql_tmp stays within the per-row budget,
# nothing is left after the build, the index verifies, and its summaries and answers are the serial build's.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi

plan 8
[[ -n ${SIFT_TESTING:-} ]] || { skip 8 "needs pg_sift_test"; finish; }

NROWS=${NROWS:-300000}
MAX_TEMP_BYTES_PER_ROW=84
FORMAT=${SIFT_F2_VERSION:-2.1}

node_init ptb 0 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
sift.format_version = '$FORMAT'
max_worker_processes = 16
max_parallel_workers = 8
max_parallel_maintenance_workers = 4
min_parallel_table_scan_size = 0"
node_start ptb || bail "start failed"
D=$(dir ptb)
TMPD="$D/data/base/pgsql_tmp"

sql ptb "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE links_g (member_id int NOT NULL, group_id int NOT NULL, PRIMARY KEY (member_id, group_id))" \
	"INSERT INTO links_g SELECT m, 1 + (m * 31 + j * 13) % 64 FROM generate_series(1, 5000) m, generate_series(0, 2) j WHERE j <= m % 3 ON CONFLICT DO NOTHING" \
	"CREATE TABLE links_k (member_id int NOT NULL, kind_id int NOT NULL, PRIMARY KEY (member_id, kind_id))" \
	"INSERT INTO links_k SELECT m, 1 + (m * 17) % 16 FROM generate_series(1, 5000) m" \
	"CREATE TABLE facts (id int NOT NULL, member_id int NOT NULL, ts timestamptz NOT NULL, metric int NOT NULL, payload text NOT NULL)
		WITH (parallel_workers = 4, autovacuum_enabled = false)" \
	"INSERT INTO facts SELECT i, 1 + ((i::int8 * 7919) % 5000)::int, timestamptz '2024-01-01 00:00:00+00' + (i::int8 * 7) % 730 * interval '1 day',
		i % 1000, md5(i::text) FROM generate_series(1, $NROWS) i" \
	"VACUUM (FREEZE, ANALYZE) facts, links_g, links_k" >/dev/null || bail "setup failed"

SPEC="USING sift_col (id, member_id, ts, metric, payload) WITH (key_order = 'member_id, id',
	scope = 'group_id: member_id -> links_g(member_id, group_id); kind_id: member_id -> links_k(member_id, kind_id)')"
digest() {
	echo "SELECT 'KEYS$2|' || md5(string_agg(scope_key || ':' || rows || ':' || coalesce(time_min::text, '') || ':' || coalesce(time_max::text, '')
		|| ':' || sums::text, '|' ORDER BY scope_key)) FROM sift._test_f2_scope_keys('$1', $2);"
}
answers() {
	echo "SELECT 'ANS|' || md5(string_agg(g || ':' || k || ':' || c || ':' || s, ',' ORDER BY g, k)) FROM (
		SELECT l.group_id AS g, x.kind_id AS k, count(*) AS c, sum(f.metric) AS s FROM facts f
		JOIN links_g l ON l.member_id = f.member_id JOIN links_k x ON x.member_id = f.member_id
		WHERE f.ts >= '2024-03-01' AND f.ts < '2025-06-01' GROUP BY 1, 2) q;"
}
parse_val() { sed -n "s/^$1|//p" <<<"$2" | tail -n 1; }
tmp_bytes() { local b; b=$(du -sb "$TMPD" 2>/dev/null | cut -f1); echo "${b:-0}"; }

serial=$(sql ptb "SET maintenance_work_mem = '256MB'" "SET max_parallel_maintenance_workers = 0" "CREATE INDEX facts_ser ON facts $SPEC" \
	"$(digest facts_ser 0)" "$(digest facts_ser 1)" "$(answers)" "DROP INDEX facts_ser") || bail "serial build failed"
seq=$(sql ptb "SET sift.enable_agg = off" "SET sift.enable_col_scan = off" "SET enable_indexscan = off" "SET enable_bitmapscan = off" "$(answers)")

base_tmp=$(tmp_bytes)
: >"$D/sampling"
(
	peak=0
	while [[ -f $D/sampling ]]; do
		cur=$(($(tmp_bytes) - base_tmp))
		((cur > peak)) && { peak=$cur; echo "$peak" >"$D/peak"; }
		sleep 0.02
	done
) &
sampler=$!
par=$(sql ptb "SET maintenance_work_mem = '8MB'" "SET max_parallel_maintenance_workers = 4" "CREATE INDEX facts_idx ON facts $SPEC" \
	"SELECT 'WORKERS|' || workers_launched FROM sift._test_build_stats()" \
	"SELECT 'INFO|' || sift._test_f2_scope_info('facts_idx', 0)" \
	"SELECT 'SIZE|' || pg_relation_size('facts_idx')") || bail "parallel build failed"
rm -f "$D/sampling"
wait "$sampler"
peak=$(cat "$D/peak" 2>/dev/null || echo 0)
size=$(parse_val SIZE "$par")
info=$(parse_val INFO "$par")
flags=$(sed -n 's/.* flags=\([0-9a-f]*\).*/\1/p' <<<"$info")
diag "Format $FORMAT parallel build: workers=$(parse_val WORKERS "$par") index=${size}B peak_temp=${peak}B temp_bytes_per_row=$(awk -v p="$peak" -v n="$NROWS" 'BEGIN { printf "%.2f", p / n }') $info"

check "Format $FORMAT uses the expected L1 shape" \
	test -n "$flags" -a "$(( (16#${flags:-0} >> 21) & 1 ))" -eq "$(( ${FORMAT#2.} >= 1 ))"
check "the build ran parallel workers and summarized the scopes with its parts" \
	test "$(parse_val WORKERS "$par")" -ge 1 -a -n "$(grep -o 'fused=[1-9]' <<<"$(parse_val INFO "$par")")"
check "the peak of the temporary files stays within $MAX_TEMP_BYTES_PER_ROW bytes per row ($peak bytes for $NROWS rows)" \
	test "$peak" -le "$((NROWS * MAX_TEMP_BYTES_PER_ROW))"
check "no temporary file is left (pg_ls_tmpdir, pgsql_tmp)" \
	test "$(sql ptb "SELECT count(*) FROM pg_ls_tmpdir()")" -eq 0 -a "$(find "$TMPD" -mindepth 1 2>/dev/null | wc -l)" -eq 0
check "sift.col_verify and sift.check pass" \
	test "$(sql ptb "SELECT sift.col_verify('facts_idx', true) IS NOT NULL" "SELECT count(*) FROM sift.check('facts_idx', true)" | tr '\n' ' ')" = "t 0 "
post=$(sql ptb "$(digest facts_idx 0)" "$(digest facts_idx 1)" "$(answers)")
check "both scope summaries are the serial build's" \
	test "$(parse_val KEYS0 "$post")" = "$(parse_val KEYS0 "$serial")" -a "$(parse_val KEYS1 "$post")" = "$(parse_val KEYS1 "$serial")"
check "the answers are the serial build's and the heap's" \
	test -n "$(parse_val ANS "$post")" -a "$(parse_val ANS "$post")" = "$(parse_val ANS "$serial")" -a "$(parse_val ANS "$post")" = "$(parse_val ANS "$seq")"
traps=$(grep -cE 'TRAP:|PANIC:|terminated by signal|temporary file leak|snapshot reference leak' <(node_log ptb) || true)
check "the server log has no crash or leak warning ($traps)" test "$traps" -eq 0

finish
