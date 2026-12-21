#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

done_testing
node_init ma 0 "autovacuum = off
sift.async_maintenance = off
max_worker_processes = 12
max_parallel_workers = 8
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0
jit = off
log_min_error_statement = panic
log_min_messages = log
sift.test_create_format1 = off
sift.test_limits = 'f2_granule_rows=64'"
node_start ma || bail "start failed"
D=$(dir ma)
sql ma "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"
diag "block_size $(sql ma 'SHOW block_size')"

gate=17200
offset=0
verify() {
	python3 -I - "$D" "$@" <<'PY'
import collections
import json
import pathlib
import sys

directory = pathlib.Path(sys.argv[1])
n, planned, workers, leader, kb, mult, groups = map(int, sys.argv[2:])
budget = kb * mult * 1024
plan = (directory / "plan").read_text()
root = json.JSONDecoder().raw_decode(plan.lstrip())[0][0]["Plan"]
checks = []

def test(name, value):
    checks.append(("PASS" if value else "FAIL", name))

def read(file):
    events = collections.defaultdict(list)
    waiting = {}
    for line in (directory / file).read_text().splitlines():
        if line.startswith("wait|"):
            _, pid, parent = line.split("|")
            waiting[int(pid)] = int(parent)
        else:
            pid, event, *data = line.split()
            row = dict(pid=int(pid))
            for item in data:
                key, val = item.split("=")
                row[key] = int(val) if val.isdigit() else val
            events[event].append(row)
    return events, waiting

before, first = read("before")
after, last = read("after")
final, _ = read("final")
assert first and first == last and len(set(first.values())) == 1
parent = next(iter(first.values()))
assert (parent in first) == bool(leader)
assert len(first) == len(before["input"]) == len(after["handoff"])
assert before["input"] == after["input"] == final["input"]
assert after["handoff"] == final["handoff"]
assert not before["claim"] and not before["handoff"] and not after["merge"] and not after["free"]
assert not after["writer_end"]
assert f"parity|{groups}|{n}|0" in plan and "held|0" in plan
assert root["Actual Rows"] == groups
output, = (line.split("|") for line in plan.splitlines() if line.startswith("output|"))
assert 0 < int(output[1]) <= int(output[2])
print("OUTPUT", *output[1:])
if kb == 512:
    planned = 0 if leader else 1
if planned:
    assert root["Workers Planned"] == planned
    launched = root["Workers Launched"]
    assert launched == len(first) - leader and launched > 0
    assert launched == workers or kb == 512
    node, = root["Plans"]
else:
    launched = 0
    node = root
assert node["Custom Plan Provider"] == "Sift Aggregate" and node["Parallel Aware"] == bool(planned)
assert node["Actual Loops"] == len(first)
assert node["Sift"]["Granules"]["Scanned"] == n // 64
io = ["Shared Hit Blocks", "Shared Read Blocks", "Shared Dirtied Blocks", "Shared Written Blocks",
      "Temp Read Blocks", "Temp Written Blocks", "WAL Bytes"]
print("IO", *(node[k] for k in io))
print("PLAN", node["Sift"])
print("TOPOLOGY", planned, launched, leader, parent)
if planned:
    layout, = before["layout"]
    coord, = before["coordinator"]
    end, = final["shutdown"]
    detach, = final["detach"]
    assert detach["pid"] == parent and not after["detach"]
    assert layout["pid"] == coord["pid"] == end["pid"] == parent and coord["participating"] == leader
    assert layout["plan"] == planned and layout["bound"] == budget
    strategy = 1 if n == 16384 and planned == 2 else 2
    assert layout["strategy"] == strategy
    work = node["Sift"]["Parallel Work"]
    assert work["Strategy"] == ("Partial aggregation and merge" if strategy == 1 else "Repartition groups by hash")
    assert work["Partial Records Merged"] == end["recs"] and 0 <= work["Work Batches Stolen"] <= len(final["claim"])
    assert work["Partial Merge Bytes"] == end["payload"]
    assert before["layout"] == after["layout"] == final["layout"]
    assert before["coordinator"] == after["coordinator"] == final["coordinator"]
    assert all(row["seg"] == layout["seg"] for values in final.values() for row in values if "seg" in row)
    assert sum(layout[k] for k in "align header refs dead queue coord plain dist stats lookup".split()) == layout["shared"]
    assert layout["coord"] > layout["pool"] > 0 and coord["meta"] > 0
    print("LAYOUT", layout, coord)
    print("FINAL", end)
    assert end["rows"] == n and end["groups"] == groups and end["active"] == 0
    fixed = layout["shared"] + coord["meta"]
    assert end["peak"] == fixed + len(first) * ((budget - fixed) // (planned + leader)) <= budget
    if end["escalated"]:
        assert strategy == 1 and end["spills"] > 0
    keeper = strategy == 1 and not end["escalated"]
    assert end["recs"] == sum(e["groups"] for e in final["export"]) == sum(e["recs"] for e in final["writer_end"])
    assert end["payload"] == sum(e["payload"] for e in final["writer_end"])
    assert len(final["writer_end"]) == len(first) == len(final["end"])
    assert len(after["make"]) == len(first) and not after["bound"] and not after["end"]
    assert sum(e["groups"] for e in final["end"]) == groups
    assert sum(e["rows"] for e in final["end"]) == n
    assert sorted(i for e in final["claim"] for i in range(e["start"], e["start"] + e["n"])) == list(range(n // 64))
    assert sum(e["rows"] for e in after["handoff"]) == n
    assert sum(e["grans"] for e in after["handoff"]) == n // 64
    assert sum(e["claims"] for e in after["handoff"]) == work["Work Batches Stolen"]
    partitions = work["Hash Partitions"]
    assert 0 < partitions <= (256 if planned >= 4 else 64) and partitions & (partitions - 1) == 0
    assert sorted(e["part"] for e in final["merge"] if not e["keep"]) == list(range(partitions))
    assert not any(e["keep"] for e in final["merge"])
    assert end["parts"] == (0 if keeper else partitions)
    assert len(final["bound"]) == keeper
    assert len(final["claim"]) > 0 and end["recs"] > 0
    assert all(e["rows"] > 0 for e in after["handoff"])
    if kb == 512:
        assert end["spills"] > 0 and node["Temp Written Blocks"] > 0
    if planned == 2 and kb == 4096:
        assert all(e["exported"] == 0 and e["groups"] <= groups for e in after["handoff"])
        assert all(e["groups"] <= groups for e in final["export"])
        assert len(final["export"]) == len(first) - keeper
    if groups == 17:
        assert keeper
    if groups == 17 or n in (1024, 4096):
        test("no-spill", end["spills"] == node["Temp Read Blocks"] == node["Temp Written Blocks"] == 0)
    for pid in first:
        makes = [e for e in final["make"] if e["pid"] == pid]
        assert len(makes) == sum(e["pid"] == pid for e in final["free"])
        assert makes[0]["owner"] == ("whole" if strategy == 1 else "scan")
        assert all(e["request"] == e["grant"] for e in makes)
        a, = (e for e in before["input"] if e["pid"] == pid)
        b, = (e for e in after["handoff"] if e["pid"] == pid)
        done, = (e for e in final["end"] if e["pid"] == pid)
        assert a["slot"] == b["slot"] == done["slot"] and b["rows"] == done["rows"]
        assert a["grant"] == makes[0]["grant"] == b["grant"]
        assert a["class"] == makes[0]["class"] == b["class"]
        assert sum(e["pid"] == pid for e in final["writer_end"]) == 1
        assert 0 <= b["claims"] <= sum(e["pid"] == pid for e in final["claim"])
        assert b["rows"] == 64 * b["grans"]
        assert b["direct"] >= a["direct"] >= makes[0]["direct"]
        assert a["source"] == 0 < b["source"] and not after["source_end"]
        assert sum(e["pid"] == pid for e in final["source_end"]) == 1
        assert all(m["grant"] == a["merge"] for m in makes if m["owner"] == "merge")
    overhead = layout["shared"] + coord["meta"]
    writer = sum(e["direct"] for e in before["input"]) - sum(e["direct"] for e in before["make"])
    assert writer > 0 and len(before["make"]) == len(first)
    assert all(e["claims"] == e["rows"] == 0 for e in before["input"])
    print("OWNERS", before["make"])
    print("MERGE", [e for e in final["make"] if e["owner"] == "merge"][:len(first)], final["bound"])
    print("SINKS", final["writer_end"], final["end"])
    print("WORK", len(final["claim"]), len(final["export"]), len(final["merge"]), len(final["make"]), len(final["free"]))
else:
    assert not final["layout"] and not final["coordinator"] and len(final["free"]) == 1
    assert final["free"][0]["pid"] == parent and final["handoff"][0]["request"] == budget
    overhead = writer = 0
for phase in ("input", "handoff"):
    records = final[phase]
    assert {e["pid"] for e in records} == first.keys()
    assert all(e["live"] > 0 and e["grant"] > 0 for e in records)
    if planned:
        assert sorted(e["slot"] for e in records) == list(range(len(first)))
        assert all(e["worker"] == (e["pid"] != parent) and e["gen"] == layout["gen"] for e in records)
    grant = sum(e["grant"] for e in records)
    live = sum(e["live"] for e in records)
    print("RECORDS", phase, records)
    print("TOTAL", phase, len(records), overhead, writer, grant, live, overhead + live, overhead + live + writer, budget)
    if planned:
        limit = (budget - overhead) // (planned + leader)
        assert all(e["class"] == 1 and e["effective"] == e["grant"] == e["merge"] for e in records)
        assert all(e["parent"] == "agg_participant" for e in final["make"])
        test(phase + "-tree", all(e["live"] <= e["grant"] and e["query"] <= limit for e in records))
        print("CEILING", phase, limit)
        test(phase + "-grant", all(e["grant"] <= limit for e in records))
    else:
        test(phase + "-grant", grant <= budget)
    test(phase + "-live", overhead + live + writer <= budget)
for status, label in checks:
    print(status, label)
PY
}

results() {
	local status label
	diag "$1"
	while read -r status label; do
		check "$gate $label" test "$status" = PASS
	done < <(grep -E '^(PASS|FAIL) ' <<<"$1")
}
raw() {
	local lead=0 slots=$((gate + $(phase SIFT_TEST_PHASE_MEM_SLOTS))) pid=() i
	tap_tx_hold ma slots "SELECT pg_advisory_lock($slots)"
	for i in 1 2; do
		sql ma "SET work_mem='128kB'" "SET hash_mem_multiplier=2" "SET maintenance_work_mem='1MB'" \
			"SET sift.max_server_memory_usage='256MB'" "SET sift.test_phase_gate=$gate" \
			"SELECT * FROM sift._test_mem_admission()" >"$D/raw$i" &
		pid+=($!)
	done
	snapshot "$slots" 2 raw
	tap_tx_release slots
	for i in "${pid[@]}"; do wait "$i" || bail "allocator"; done
	diag "$(<"$D/raw")"
	awk -F'[ |]' '/^wait/ {pid[$2]++} / slot / {seen[$1,$3,$4]++} END {
		for (p in pid) for (i=0; i<2; i++) for (j=1; j<=3; j++)
			if (seen[p,"owner=" (j==1?"work":j==2?"hash":"maint"),"id=" i] != 1) exit 1
	}' "$D/raw" || bail "allocator ownership"
	[[ $(grep -c '^wait|' "$D/raw") == 2 && $(grep -c ' slot ' "$D/raw") == 12 ]] || bail "simultaneous owners"
	cmp "$D/raw1" "$D/raw2" || bail "allocator mismatch"
	[[ $(wc -l <"$D/raw1") == 38 ]] || bail "allocator cases"
	results "$(awk -F'|' '{print (($1 == "ledger" || $1 == "context" || $1 ~ /[.]reserved/ ? $2 == $3 : $2 <= $3) ? "PASS" : "FAIL"), $1, $2, $3}' "$D/raw1")"
}

hold() {
	input=$((gate + $(phase SIFT_TEST_PHASE_AGG_INPUT)))
	handoff=$((gate + $(phase SIFT_TEST_PHASE_AGG_HANDOFF)))
	sess_say gates "SELECT pg_advisory_lock($input), pg_advisory_lock($gate), pg_advisory_lock($handoff); \echo held$gate"
	wait_for "grep -qx held$gate $D/gates.out" 60 || bail "gate acquisition"
}
arrived() {
	local key=$1 needed=$2
	[[ $(sql ma "WITH waiters AS (
			SELECT l.pid, coalesce(a.leader_pid,a.pid) AS owner
			FROM pg_locks l JOIN pg_stat_activity a USING(pid)
			WHERE l.locktype='advisory' AND l.objid=$key AND NOT l.granted
		)
		SELECT CASE WHEN $needed>0 THEN count(*)=$needed ELSE
			count(*)>0 AND count(*)=(SELECT count(*) FROM pg_stat_activity
				WHERE leader_pid IN (SELECT owner FROM waiters)) + $lead END FROM waiters") == t ]]
}
snapshot() {
	local key=$1 count=$2 file=$3
	if (( key )); then
		wait_for "arrived $key $count || [[ -f $D/done ]]" 60 || bail "stalled $key"
	fi
	sql ma "SELECT 'wait', l.pid, coalesce(a.leader_pid, a.pid) FROM pg_locks l JOIN pg_stat_activity a USING(pid)
			WHERE l.locktype='advisory' AND l.objid=$key AND NOT l.granted" \
		"SELECT substring(line from 'ADMIT $gate (.*)') FROM regexp_split_to_table(pg_read_file('$D/postgres.log', $offset, (pg_stat_file('$D/postgres.log')).size), E'\\n') line
			WHERE line LIKE '%ADMIT $gate %'" >"$D/$file" || bail "reader"
}
facts() {
	local stored
	stored=$(sql ma "DROP TABLE IF EXISTS facts" \
		"CREATE TABLE facts AS SELECT i AS id, i % 257 AS k, i % 17 AS v FROM generate_series(1,$1) i" \
		"CREATE INDEX facts_col ON facts USING sift_col (id,k,v)" "VACUUM (FREEZE, ANALYZE) facts" \
		"SELECT sum(rows),sum(granules) FROM sift.parts('facts_col') WHERE level>0") || bail "load failed"
	check "$1 frozen facts" test "$stored" = "$1|$(( $1 / 64 ))"
}
run() {
	local planned=$2 launched=$3 lead=$4 kb=$5 mult=$6
	local count=$((kb == 512 ? 0 : launched + lead)) report
	((gate += 100))
	diag "case $gate $*"
	offset=$(wc -c <"$D/postgres.log")
	hold
	rm -f "$D/done"
	(sql ma "SET sift.max_server_memory_usage='256MB'" "SET work_mem='${kb}kB'" "SET hash_mem_multiplier=$mult" "SET parallel_setup_cost=0" \
		"SET parallel_tuple_cost=0" "SET min_parallel_table_scan_size=0" "SET min_parallel_index_scan_size=0" \
		"SET sift.test_item_gate=$gate" "SET sift.agg_force=on" "SET sift.test_agg_par_min_rows=0" "SET parallel_leader_participation=$lead" \
		"SET max_parallel_workers_per_gather=$planned" "SET max_parallel_workers=$launched" "SET sift.test_phase_gate=$gate" \
		"EXPLAIN (ANALYZE, TIMING OFF, BUFFERS, WAL, COSTS OFF, FORMAT JSON) CREATE TEMP TABLE got AS $q" \
		"SELECT 'held', sift._test_mem_admitted()" "SET sift.test_phase_gate=0" "SET sift.enable_agg=off" "SET sift.enable_scan=off" "SET max_parallel_workers_per_gather=0" \
		"SELECT 'output', sum(pg_column_size(g)), pg_relation_size('got') FROM got g" \
		"CREATE TEMP TABLE expected AS $q" \
		"SELECT 'parity', (SELECT count(*) FROM got), (SELECT sum(c) FROM got), count(*) FROM ((TABLE got EXCEPT ALL TABLE expected)
		 UNION ALL (TABLE expected EXCEPT ALL TABLE got)) d" >"$D/plan" 2>&1
		echo $? >"$D/done") &
	local job=$!
	snapshot "$input" "$count" before
	count=$(grep -c '^wait|' "$D/before")
	sess_say gates "SELECT pg_advisory_unlock($input);"
	if (( planned && !(kb == 512 && lead) )); then
		wait_for "arrived $gate $count || [[ -f $D/done ]]" 60 || bail "first claims"
	fi
	sess_say gates "SELECT pg_advisory_unlock($gate);"
	snapshot "$handoff" "$count" after
	sess_say gates "SELECT pg_advisory_unlock($handoff);"
	wait "$job"
	snapshot 0 0 final
	[[ $(<"$D/done") == 0 ]] || { diag "$(<"$D/plan")"; bail "query"; }
	report=$(verify "$@") || { diag "$report"; diag "$(<"$D/plan")"; bail "invalid observations $gate"; }
	ok "$gate coherent gates, claims, strategy, native groups and cleanup"
	results "$report"
	check "clean" test "$(sql ma 'SELECT count(*) FROM pg_ls_tmpdir()')" = 0
}
cancel_and_rescan() {
	local lead=1 victim
	((gate += 100))
	tap_tx_hold ma claim "SELECT pg_advisory_lock($gate)"
	sess_open ma reuse
	sess_say reuse "SET sift.max_server_memory_usage='256MB'; SET work_mem='4MB';
		SET max_parallel_workers_per_gather=2; SET parallel_setup_cost=0; SET parallel_tuple_cost=0;
		SET min_parallel_table_scan_size=0; SET min_parallel_index_scan_size=0;
		SET sift.agg_force=on; SET sift.test_agg_par_min_rows=0; SET parallel_leader_participation=on;
		BEGIN; SAVEPOINT attempt; SET LOCAL sift.test_item_gate=$gate;
		$q;"
	wait_for "arrived $gate 3" 60 || bail "cancellation gate"
	victim=$(sql ma "SELECT min(pid) FROM pg_locks JOIN pg_stat_activity USING(pid)
		WHERE locktype='advisory' AND objid=$gate AND NOT granted AND leader_pid IS NOT NULL")
	check "cancel an attached worker" test "$(sql ma "SELECT pg_cancel_backend($victim)")" = t
	tap_tx_release claim
	sess_say reuse '\echo cancelled :SQLSTATE'
	sess_say reuse "ROLLBACK TO attempt; SELECT 'rollback', sift._test_mem_admitted();
		SET enable_material=off; SET enable_hashjoin=off; SET enable_mergejoin=off;
		SET sift.test_phase_gate=$gate;
		EXPLAIN (ANALYZE, TIMING OFF, COSTS OFF) CREATE TEMP TABLE got AS
			SELECT t.i, s.* FROM (VALUES (1),(2),(3)) t(i) LEFT JOIN ($q OFFSET 0) s ON t.i > 0;
		SET sift.test_phase_gate=0; SELECT 'released', sift._test_mem_admitted();
		SET sift.enable_agg=off; SET sift.enable_scan=off; SET max_parallel_workers_per_gather=0;
		CREATE TEMP TABLE expected AS SELECT t.i, s.* FROM (VALUES (1),(2),(3)) t(i) CROSS JOIN ($q) s;
		SELECT 'parity', (SELECT count(*) FROM got), count(*) FROM ((TABLE got EXCEPT ALL TABLE expected)
			UNION ALL (TABLE expected EXCEPT ALL TABLE got)) d;
		COMMIT;
		SELECT 'visited', count(*) FROM sift._test_phases()
		WHERE backend_visits > 0 AND (phase_id = 'core.memory.grant'
			OR (phase_id = 'agg.parallel.stream' AND resource_id IN
				('node_begin.visits','stream_units.visits','write_page.visits','delete_units.visits','f2_plan_window.visits')));"
	sess_close reuse
	out=$(<"$D/reuse.out")
	diag "$out"
	check "worker cancellation rolls back its subtransaction" grep -qx 'cancelled 57014' <<<"$out"
	check "rollback releases the reservation" grep -qx 'rollback|0' <<<"$out"
	check "same backend runs three parallel executions" grep -Eq 'Gather .*loops=3' <<<"$out"
	check "all groups match after rescan" grep -qx 'parity|771|0' <<<"$out"
	check "rescan releases the reservation" grep -qx 'released|0' <<<"$out"
	check "leader visits both grant owners and all five descriptor planning owners" grep -qx 'visited|7' <<<"$out"
	check "rescan claims each granule once per execution" awk -v key="$gate" '
		$0 ~ "ADMIT "key" .* claim " {
			split($(NF-1),a,"="); split($NF,b,"=")
			for(i=a[2];i<a[2]+b[2];i++) count[i]++
		}
		END {if(length(count)!=256) exit 1; for(i=0;i<256;i++) if(count[i]!=3) exit 1}' "$D/postgres.log"
	check "no temporary files after rollback and reuse" test "$(sql ma 'SELECT count(*) FROM pg_ls_tmpdir()')" = 0
}
raw
sess_open ma gates
q="SELECT k,count(*) AS c,sum(v) FROM facts GROUP BY k"
facts 16384
distinct_grants() {
	local report job lead=1
	((gate += 100))
	tap_tx_hold ma claim "SELECT pg_advisory_lock($gate)"
	sql ma "SET sift.test_item_gate=$gate" "SET work_mem='4MB'" "SET hash_mem_multiplier=2" "SET parallel_setup_cost=0" \
		"SET parallel_tuple_cost=0" "SET min_parallel_table_scan_size=0" "SET sift.agg_force=on" \
		"SET max_parallel_workers_per_gather=2" "SET sift.test_agg_par_min_rows=0" "SET sift.test_phase_gate=$gate" \
		"EXPLAIN (ANALYZE, TIMING OFF, COSTS OFF) CREATE TEMP TABLE counts AS SELECT count(DISTINCT id) AS ids,count(DISTINCT k) AS keys FROM facts" \
		"TABLE counts" >"$D/distinct" &
	job=$!
	wait_for "arrived $gate 3" 60 || bail "distinct claims"
	tap_tx_release claim
	wait "$job" || bail "distinct execution"
	report=$(<"$D/distinct")
	check "distinct runs in parallel" grep -q 'Workers Launched: 2' <<<"$report"
	check "distinct exact counts" grep -qx '16384|257' <<<"$report"
	check "distinct stays inside the group grant" awk -v key="$gate" '
		$0 ~ "ADMIT "key" .* handoff " {
			for(i=1;i<=NF;i++) {split($i,a,"="); f[a[1]]=a[2]}
			n++; if(f["effective"]!=f["grant"] || f["live"]>f["grant"]) bad++
		}
		END {exit n!=3 || bad}' "$D/postgres.log"
}
distinct_grants
generic_grant() {
	local report
	((gate += 100))
	report=$(sql ma "SET work_mem='1MB'" "SET hash_mem_multiplier=1" "SET parallel_setup_cost=0" \
		"SET parallel_tuple_cost=0" "SET min_parallel_table_scan_size=0" "SET sift.agg_force=on" \
		"SET max_parallel_workers_per_gather=1" "SET parallel_leader_participation=off" \
		"SET sift.test_agg_par_min_rows=0" "SET sift.test_phase_gate=$gate" \
		"EXPLAIN (ANALYZE, TIMING OFF, COSTS OFF) CREATE TEMP TABLE totals AS SELECT sum(DISTINCT id) AS ids FROM facts" \
		"TABLE totals" "SET sift.test_phase_gate=0" "SET work_mem='512kB'" \
		"EXPLAIN (ANALYZE, TIMING OFF, COSTS OFF) CREATE TEMP TABLE small AS SELECT sum(DISTINCT id) AS ids FROM facts" \
		"SELECT 'small',ids FROM small") || bail "generic distinct execution"
	check "only the feasible distinct query launches a worker" test "$(grep -c 'Workers Launched: 1' <<<"$report")" = 1
	check "declined distinct exact sum" grep -qx 'small|134225920' <<<"$report"
	check "generic distinct exact sum" grep -qx '134225920' <<<"$report"
	check "generic distinct holds bounded state until handoff" awk -v key="$gate" '
		$0 ~ "ADMIT "key" .* handoff " {
			for(i=1;i<=NF;i++) {split($i,a,"="); f[a[1]]=a[2]}
			n++; if(f["effective"]!=f["grant"] || f["live"]>f["grant"]) bad++
		}
		END {exit n!=1 || bad}' "$D/postgres.log"
}
generic_grant
cancel_and_rescan
run 16384 0 0 1 4096 2 257
run 16384 2 2 1 4096 2 257
run 16384 4 4 1 4096 2 257
run 16384 4 1 1 4096 2 257
original=$q
q="SELECT v,count(*) AS c,sum(k) FROM facts GROUP BY v"
run 16384 2 2 1 4096 2 17
q=$original
for n in 1024 4096; do facts "$n"; run "$n" 2 2 1 4096 2 257; done

sql ma "DROP TABLE facts" >/dev/null
sed -n '/^CREATE TABLE facts (/,/^VACUUM (FREEZE, ANALYZE) facts;/p' "$SIFT_REPO/test/sql/agg/par/twolevel_spill_budget.sql" | sql ma || bail "spill fixture"
q="SELECT entity_id,count(*) AS c,sum(metric_a) AS sa FROM facts GROUP BY entity_id"
run 120000 2 2 0 512 1 96020
run 120000 4 4 0 512 1 96020
run 120000 4 4 1 512 1 96020
run 120000 4 4 1 8192 1 96020
sess_close gates
descriptor_stream() {
	local prev=0 n bytes initial
	sql ma "SET sift.test_limits='f2_granule_rows=64,l0_slab_flush_rows=64'" \
		"CREATE TABLE pieces(id int,k int,v int) USING sift_table WITH (autovacuum_enabled=false, parallel_workers=2)" \
		"SELECT sift.table_set_option('pieces','key_order','id')" >/dev/null || bail "descriptor fixture"
	for n in 16 64 256; do
		((gate += 100))
		sql ma >"$D/stream" <<SQL || bail "descriptor stream"
SET sift.test_limits='f2_granule_rows=64,l0_slab_flush_rows=64';
SELECT format('INSERT INTO pieces SELECT i,i%%257,i%%17 FROM generate_series(%s,%s) i',g*64+1,g*64+64)
FROM generate_series($prev,$((n-1))) g \gexec
ANALYZE pieces;
SELECT 'layout',count(*),count(*) FILTER (WHERE level=0) FROM sift.parts('pieces');
SET work_mem='4MB';
SET hash_mem_multiplier=2;
SET max_parallel_workers_per_gather=2;
SET parallel_setup_cost=0;
SET parallel_tuple_cost=0;
SET min_parallel_table_scan_size=0;
SET sift.agg_force=on;
SET sift.test_agg_par_min_rows=0;
SET sift.test_phase_gate=$gate;
EXPLAIN (ANALYZE,TIMING OFF,COSTS OFF) CREATE TEMP TABLE got AS SELECT k,count(*),sum(v) FROM pieces GROUP BY k;
SET sift.test_phase_gate=0;
SET max_parallel_workers_per_gather=0;
SET sift.enable_agg=off;
CREATE TEMP TABLE want AS SELECT i%257,count(*),sum(i%17) FROM generate_series(1,$((n*64))) i GROUP BY 1;
SELECT 'diff',count(*) FROM ((TABLE got EXCEPT ALL TABLE want) UNION ALL (TABLE want EXCEPT ALL TABLE got)) d;
SQL
		out=$(<"$D/stream")
		check "$n one-granule parts" grep -qx "layout|$n|$n" <<<"$out"
		check "$n parts visit each granule" grep -q "Granules: $n scanned" <<<"$out"
		check "$n parts launch both workers" grep -q 'Workers Launched: 2' <<<"$out"
		check "$n parts answer each group once" grep -qx 'diff|0' <<<"$out"
		bytes=$(awk -v key="$gate" '$0 ~ "ADMIT "key" .* layout " {
			for(i=1;i<=NF;i++) if($i ~ /^(refs|dead|queue)=/) {split($i,a,"="); b+=a[2]}
			print b}' "$D/postgres.log")
		diag "$n parts descriptor DSM bytes=$bytes"
		check "$n parts share a bounded descriptor window" test "$bytes" -le 65536
		if ((prev == 0)); then initial=$bytes; fi
		check "$n parts leave DSM size unchanged" test "$bytes" = "$initial"
		check "$n parts leave no descriptor files" test "$(sql ma 'SELECT count(*) FROM pg_ls_tmpdir()')" = 0
		prev=$n
	done
}
descriptor_stream
finish
