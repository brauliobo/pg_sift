#!/usr/bin/env bash
# The worker of the Vulkan device ends while queries run on it: every query answers with the rows of the CPU, none fails, and the next one gets a new worker. A cancelled query
# leaves the worker able to serve. gpu_test.required=on (PGOPTIONS) makes a server without a usable device a failure; elsewhere the script is skipped.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

required=; [[ ${PGOPTIONS:-} != *gpu_test.required=on* ]] || required=1
node_init gpu 0 "autovacuum = off
sift.gpu = on
sift.gpu_min_rows = 1
seq_page_cost = 1000
random_page_cost = 1000
max_parallel_workers_per_gather = 0"
node_start gpu || bail "start failed"
sql gpu "CREATE EXTENSION pg_sift" \
	"CREATE TABLE items (id int, k int, v int) WITH (autovacuum_enabled = false)" \
	"INSERT INTO items SELECT i, hashint4(i) & 16383, (i::bigint * 7919) % 100003 - 50000 FROM generate_series(1, 1000000) i" \
	"CREATE INDEX items_col ON items USING sift_col (id, k, v)" "VACUUM (FREEZE, ANALYZE) items" >/dev/null || bail "load failed"

Q="SELECT md5(string_agg(x::text, ',' ORDER BY k)) FROM (SELECT k, count(*), sum(v), min(v) FROM items GROUP BY k) x"
gpu_line() { sql gpu "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) SELECT k, count(*), sum(v), min(v) FROM items GROUP BY k" | sed -n 's/^ *GPU: //p'; }
# the worker has no database, so pg_stat_activity does not list it
worker() { pgrep -P "$(head -1 "$(dir gpu)/data/postmaster.pid")" -f 'sift gpu'; }
end_worker() { local pid; pid=$(worker) && kill -TERM "$pid" 2>/dev/null; }
on_device() { [[ $(gpu_line) == *'shared worker'* ]]; }

line=$(gpu_line)
if [[ $line != *'shared worker'* ]]; then
	[[ -z $required ]] || { plan 1; bail "no device ran the scan: $line"; }
	echo "1..0 # SKIP no Vulkan device: $line"; exit 0
fi
plan 6
want=$(sql gpu "SET sift.gpu = off" "$Q")
check "the device gives the rows of the CPU" test "$(sql gpu "$Q")" == "$want"

# a session runs the query again and again while the worker is ended; psql stops at the first error
for _ in $(seq 12); do echo "$Q;"; done | node_psql gpu >"$TAPDIR/answers" 2>"$TAPDIR/errors" &
client=$!
ended=0
while kill -0 $client 2>/dev/null; do
	end_worker && ended=$((ended + 1))
	sleep 0.2
done
wait $client; rc=$?
out=$(<"$TAPDIR/errors")
check "no query fails when its worker ends (ended $ended times)" test "$rc $((ended > 0))" == "0 1"
check "every query gives the rows of the CPU" test "$(sort "$TAPDIR/answers" | uniq -c | awk '{print $1, $2}')" == "12 $want"
check "a new worker serves the next query" on_device

pid=$(worker)
for ms in 5 20 60; do sql gpu "SET statement_timeout = $ms" "$Q" >/dev/null 2>&1; done
check "a cancelled query leaves the worker running" test -n "$pid" -a "$(worker)" == "$pid"
check "the worker serves after a cancelled query" test "$(sql gpu "$Q")" == "$want"
end_worker; wait_for '! worker >/dev/null' 10
finish
