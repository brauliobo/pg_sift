#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ ${SIFT_FORMAT:-2} != 1 && -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs Format 2 and pg_sift_test'; exit 0; }
done_testing
node_init ranges 0 "autovacuum = off
sift.async_maintenance = off
max_worker_processes = 8
max_parallel_workers = 4
max_parallel_workers_per_gather = 0
jit = off
max_parallel_maintenance_workers = 2
min_parallel_table_scan_size = 0
statement_timeout = '60s'"
node_start ranges || bail "start"
D=$(dir ranges)

sql ranges <<'SQL' >/dev/null || bail "fixtures"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_visibility;
CREATE TABLE sparse (id int, amount int, note int, pad text) WITH (fillfactor = 70, parallel_workers = 2);
CREATE TABLE dirty (LIKE sparse) WITH (fillfactor = 70, parallel_workers = 2);
INSERT INTO sparse SELECT i, i % 97, 0, repeat('x', 140) FROM generate_series(1, 12000) i;
INSERT INTO dirty SELECT * FROM sparse;
VACUUM (FREEZE, ANALYZE) sparse, dirty;
ALTER TABLE sparse ALTER COLUMN pad SET STORAGE PLAIN;
UPDATE sparse SET note = 1 WHERE id IN (1, 41, 81);
UPDATE dirty SET note = 1;
SQL

temp_bytes() { sql ranges "SELECT temp_bytes FROM pg_stat_database WHERE datname = current_database()"; }
heap_blocks() { sql ranges "SELECT pg_relation_size('$1') / current_setting('block_size')::int"; }
gate_waiting() {
	[[ $(sql ranges "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory'
		AND classid = 20983 AND objid = $1 AND objsubid = 2 AND NOT granted") == 1 ]]
}

capture() {
	local table=$1 limit=$2 before=$3
	local pages selected main workers total temp
	pages=$(heap_blocks "$table") || bail "heap size"
	read -r main selected < <(sed -n 's/^.*sift validation candidates: main_fork_blks=\([0-9]*\) blocks_selected=\([0-9]*\)$/\1 \2/p' "$D/build.out") || bail "candidate block stats"
	workers=$(sed -n 's/^.*sift concurrent validation: \([0-9]*\) parallel workers,.*/\1/p' "$D/build.out")
	total=$(sed -n 's/^.*sift validation counters: blocks=\([0-9]*\) leader_scans=.*$/\1/p' "$D/build.out")
	temp=$(temp_bytes) || bail "temp stats"
	diag "$table main_fork_blks=$main/$pages blocks_selected=$selected total_validation_blks=$total temp_bytes=$((temp - before)) workers_launched=$workers"
	check "$table scans at most ${limit}% of the heap for missing TIDs" \
		test "$((100 * main))" -le "$((limit * pages))"
	check "$table validation launches workers and uses zero temp bytes" test "${workers:-0}" -gt 0 -a "$temp" -eq "$before"
	if [[ $table == sparse ]]; then
		check "sparse total validation fetches stay within 10% of the heap" test "$((100 * total))" -le "$((10 * pages))"
	else
		check "the all-dirty control visits every heap block" test "$selected" -eq "$pages"
	fi
}

out=$(sql ranges "SELECT all_visible >= 0.98 * pg_relation_size('sparse') / current_setting('block_size')::int
	FROM pg_visibility_map_summary('sparse')") || bail "count initial dirty pages"
check "at least 98% of the sparse heap starts all-visible" test "$out" = t

build_pages=$(heap_blocks sparse) || bail "build heap extent"
sess_open ranges gate
sess_say gate "SELECT pg_advisory_lock(20983, 8), pg_advisory_lock(20983, 20); SELECT 'locked';"
wait_for "grep -qx locked '$D/gate.out'" 20 || bail "take build gates"
before=$(temp_bytes) || bail "temp stats"
sess_open ranges build
sess_say build '\set ON_ERROR_STOP on'
sess_say build "LOAD 'pg_sift'; SET sift.test_build_gate = on; SET client_min_messages = DEBUG1;
	SET maintenance_work_mem = '1MB'; SET sift.test_limits = 'f2_granule_rows=256';
	CREATE INDEX CONCURRENTLY sparse_col ON sparse USING sift_col (id, amount, note)
	  WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
	SELECT 'finished';"
wait_for "gate_waiting 8" 20 || bail "phase 1 gate"
out=$(sql ranges <<'SQL'
SELECT ctid::text AS original FROM sparse WHERE id = 121 \gset
UPDATE sparse SET amount = 501, pad = repeat('y', 3500) WHERE id = 121;
SELECT split_part(ctid::text, ',', 1) <> split_part(:'original', ',', 1) FROM sparse WHERE id = 121;
DELETE FROM sparse WHERE id = 161;
INSERT INTO sparse VALUES (12001, 502, 0, repeat('z', 1700));
SQL
) || bail "pre-ready DML"
check "pre-ready UPDATE moves the tuple to a different block" test "$out" = t
check "pre-ready writes extend the heap past the build extent" test "$(heap_blocks sparse)" -gt "$build_pages"
sess_say gate "SELECT pg_advisory_unlock(20983, 8);"
wait_for "gate_waiting 20" 20 || bail "phase 2 gate"
out=$(sql ranges "SELECT indisready AND NOT indisvalid FROM pg_index WHERE indexrelid = 'sparse_col'::regclass") || bail "readiness"
check "writers see the ready index during validation" test "$out" = t
sql ranges "UPDATE sparse SET amount = 503, pad = repeat('u', 3500) WHERE id = 201" \
	"DELETE FROM sparse WHERE id = 241" \
	"INSERT INTO sparse VALUES (12002, 504, 0, repeat('v', 1700))" >/dev/null || bail "post-ready DML"
sess_close gate
sess_close build
grep -qx finished "$D/build.out" || bail "sparse CIC: $(tail -20 "$D/build.out")"
capture sparse 10 "$before"

parity=$(sql ranges <<'SQL'
CREATE TABLE oracle AS TABLE sparse;
CREATE INDEX oracle_col ON oracle USING sift_col (id, amount, note)
  WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
ANALYZE sparse, oracle;
SET enable_seqscan = off;
EXPLAIN (COSTS OFF) SELECT id, amount, note FROM sparse WHERE id > 0;
EXPLAIN (COSTS OFF) SELECT id, amount, note FROM oracle WHERE id > 0;
CREATE TEMP TABLE got AS SELECT id, amount, note FROM sparse WHERE id > 0;
CREATE TEMP TABLE want AS SELECT id, amount, note FROM oracle WHERE id > 0;
SELECT count(*) = 12000 AND count(DISTINCT id) = 12000
  AND count(*) FILTER (WHERE (id, amount) IN ((121,501), (12001,502), (201,503), (12002,504))) = 4
  AND count(*) FILTER (WHERE id IN (161,241)) = 0 FROM got;
SELECT NOT EXISTS (TABLE got EXCEPT ALL TABLE want) AND NOT EXISTS (TABLE want EXCEPT ALL TABLE got);
SQL
) || bail "index parity"
check "concurrent query uses its Sift index" grep -q 'sparse_col' <<<"$parity"
check "non-concurrent oracle uses its Sift index" grep -q 'oracle_col' <<<"$parity"
check "index plans have exact bidirectional EXCEPT ALL parity and each moved row appears once" test "$(tail -2 <<<"$parity")" = $'t\nt'

before=$(temp_bytes) || bail "temp stats"
sess_open ranges build
sess_say build '\set ON_ERROR_STOP on'
sess_say build "LOAD 'pg_sift'; SET client_min_messages = DEBUG1; SET maintenance_work_mem = '1MB';
	SET sift.test_limits = 'f2_granule_rows=256';
	CREATE INDEX CONCURRENTLY dirty_col ON dirty USING sift_col (id, amount, note) WITH (key_order = 'id', preagg = 'off');
	SELECT 'finished';"
sess_close build
grep -qx finished "$D/build.out" || bail "all-dirty CIC: $(tail -20 "$D/build.out")"
capture dirty 105 "$before"

slab_parity() {
	local result
	result=$(sql ranges <<'SQL'
CREATE TABLE twin AS TABLE slab;
CREATE INDEX twin_col ON twin USING sift_col (id,v) WITH (key_order='id', preagg='off', track_changes='ctid');
ANALYZE slab, twin;
CREATE TEMP TABLE native AS SELECT id,v FROM twin;
SET enable_seqscan = off;
EXPLAIN (COSTS OFF) SELECT id,v FROM slab WHERE id <> 0;
EXPLAIN (COSTS OFF) SELECT id,v FROM twin WHERE id <> 0;
CREATE TEMP TABLE actual AS SELECT id,v FROM slab WHERE id <> 0;
CREATE TEMP TABLE ordinary AS SELECT id,v FROM twin WHERE id <> 0;
SELECT NOT EXISTS (TABLE actual EXCEPT ALL TABLE native) AND NOT EXISTS (TABLE native EXCEPT ALL TABLE actual)
   AND NOT EXISTS (TABLE actual EXCEPT ALL TABLE ordinary) AND NOT EXISTS (TABLE ordinary EXCEPT ALL TABLE actual)
   AND NOT EXISTS (SELECT FROM sift.check('slab_col',true));
DROP TABLE twin;
SQL
	) || bail "slab oracle"
	check "concurrent and ordinary plans use both indexes" test "$(grep -Ec 'slab_col|twin_col' <<<"$result")" -eq 2
	check "exact heap and ordinary-index parity, clean check" test "$(tail -1 <<<"$result")" = t
}

writer_wait() {
	[[ $(sql ranges "SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a USING (pid)
		WHERE locktype='virtualxid' AND NOT granted AND a.query LIKE 'CREATE INDEX CONCURRENTLY slab_col%'") == 1 ]]
}

membership_ok() {
	awk -v heads="$heads" -v workers="$workers" -v changed="$changed" -v extra="$extra" -v prefix="$prefix" -v missing="$missing" '
		/validation slabs:/ {
			for (i=1; i<=NF; i++) {split($i, f, "="); x[f[1]]=f[2]}
			participants[x["participant"]]++
			if (x["probes"] == 0) next
			if (x["heads"] != heads || x["changed"] != changed || x["pages"] != heads || x["tids"] != extra ||
				x["prefix"] != 1024*prefix || x["remaps"] != 0 || x["accesses"] > 2*(x["probes"] + extra + heads) ||
				x["reads"] > x["accesses"] || x["writes"] > x["accesses"] || x["peak"] > 196608 || x["membership"] > 65536 || x["decoder"] > 65536) bad++
			if (extra ? !(x["reads"] && x["writes"]) : x["reads"] + x["writes"]) bad++
			misses += x["misses"]
			probes += x["probes"]
		}
		END {
			for (i=-1; i<workers; i++) if (participants[i] != 1) bad++
			exit (bad || misses != missing+changed || probes != misses+extra)
		}'
}

progress_at() {
	wait_for "locate_waiting ranges $1" 30 || bail "progress gate: $(tail -5 "$D/build.out")"
	sql ranges "SELECT pid,blocks_total,blocks_done FROM pg_stat_progress_create_index WHERE relid='slab'::regclass"
}

validate_slabs() {
	local heads=$1 workers=$2 pages=$3 windows=$4 mode=${5:-stable} version=${6:-2.1}
	local stats out selected extra=0 prefix=32 changed=0 gate_id=0 tracking=ctid words=$(((pages+63)/64))
	local missing=128 spill=0 plan_gate done_gate initial final
	if [[ $mode == store ]]; then missing=6144; spill=1; fi
	if [[ $mode == visible ]]; then extra=$heads; prefix=1; tracking=off; fi
	if [[ $mode == flush || $mode == cancel ]]; then gate_id=$((8100 + $(phase SIFT_F2_GATE_LOCATE_MISS))); fi
	sql ranges "CREATE TABLE slab (id bigint, v int, pad text DEFAULT repeat('x', 1000)) WITH (parallel_workers=2)" \
		"INSERT INTO slab (id,v) SELECT -i,i FROM generate_series(1, $((7*pages-missing-1-heads-extra))) i" \
		"VACUUM (FREEZE, ANALYZE) slab" >/dev/null || bail "slab heap"
	sess_open ranges gate
	sess_say gate "SELECT pg_advisory_lock(20983, 8), pg_advisory_lock(20983, 20); SELECT 'locked';"
	wait_for "grep -qx locked '$D/gate.out'" 20 || bail "take slab gates"
	sess_open ranges build
	sess_say build '\set ON_ERROR_STOP on'
	sess_say build "LOAD 'pg_sift'; SET sift.test_build_gate = on; SET client_min_messages = DEBUG1;
		SET maintenance_work_mem='1MB'; SET work_mem='4MB'; SET max_parallel_maintenance_workers=$workers;
		SET sift.format_version='$version'; SET sift.test_limits='validation_words=4,validation_tid_kb=$prefix';
		SET sift.test_phase_gate=$((gate_id || extra ? 8100 : 0)); SET sift.test_par_workers=0;
		CREATE INDEX CONCURRENTLY slab_col ON slab USING sift_col (id,v)
		  WITH (key_order='id', preagg='off', track_changes='$tracking');
		SELECT 'finished';"
	wait_for "gate_waiting 8" 20 || bail "slab build: $(tail -8 "$D/build.out")"
	sql ranges "INSERT INTO slab (id,v) SELECT 100000+i,i FROM generate_series(1,$missing) i" >/dev/null || bail "missing roots"
	out=$(sql ranges "BEGIN" "UPDATE slab SET pad=repeat('y',1000) WHERE id=100000+$missing" \
		"SELECT pg_stat_get_xact_tuples_hot_updated('slab'::regclass)" "COMMIT") || bail "HOT update"
	check "one missing root has a HOT successor" test "$out" = 1
	if ((extra)); then
		sess_open ranges writer
		sess_say writer "BEGIN; LOCK TABLE slab IN ROW EXCLUSIVE MODE; SELECT 'holding';"
		wait_for "grep -qx holding '$D/writer.out'" 20 || bail "writer lock"
	fi
	sess_say gate "SELECT pg_advisory_unlock(20983, 8);"
	if ((extra)); then
		wait_for writer_wait 20 || bail "wait for writer"
		sql ranges "SELECT sift._test_f2_split_many('slab_col',1,NULL,$heads-1,1000)" >/dev/null || bail "split before snapshot"
		sql ranges <<SQL >/dev/null || bail "visible inserts"
SELECT format('INSERT INTO slab (id,v) VALUES (%s,2)', i*1000+333) FROM generate_series(0,$heads-1) i \gexec
SQL
		out=$(sql ranges "SELECT count(*) FROM sift._test_f2_partitions('slab_col') WHERE has_slab") || bail "visible heads"
		[[ $out == "$heads" ]] || bail "only $out visible heads"
		sess_say writer "COMMIT;"
		sess_close writer
	fi
	wait_for "gate_waiting 20" 20 || bail "slab ready"
	out=$(sql ranges "SELECT indisready AND NOT indisvalid FROM pg_index WHERE indexrelid='slab_col'::regclass") || bail "readiness"
	check "slab index ready and invalid" test "$out" = t
	if ((!extra)); then
		sql ranges "SELECT sift._test_f2_split_many('slab_col',1,NULL,$heads-1,1000)" >/dev/null || bail "split partitions"
	fi
	sql ranges <<SQL >/dev/null || bail "write heads"
SELECT format('INSERT INTO slab (id,v) VALUES (%s, 1)', i*1000+555) FROM generate_series(0,$heads-1) i \gexec
SQL
	out=$(sql ranges "SELECT count(*),count(*) FILTER (WHERE has_slab) FROM sift._test_f2_partitions('slab_col')") || bail "heads"
	[[ $out == "$heads|$heads" && $(heap_blocks slab) == "$pages" ]] || bail "geometry $out blocks=$(heap_blocks slab)"
	selected=$(sql ranges "SELECT $pages-all_visible FROM pg_visibility_map_summary('slab')") || bail "selected blocks"
	if ((gate_id)); then
		sess_open ranges change
		sess_say change "SELECT pg_advisory_lock($gate_id); SELECT 'held';"
		wait_for "grep -qx held '$D/change.out'" 20 || bail "take lookup gate"
	fi
	if ((extra)); then
		plan_gate=$((8100 + $(phase SIFT_F2_GATE_VALIDATE_PLAN)))
		done_gate=$((8100 + $(phase SIFT_F2_GATE_VALIDATE_DONE)))
		sess_open ranges progress
		sess_say progress "SELECT pg_advisory_lock($plan_gate), pg_advisory_lock($done_gate); SELECT 'held';"
		wait_for "grep -qx held '$D/progress.out'" 20 || bail "progress locks"
	fi
	sess_close gate
	if ((extra)); then
		initial=$(progress_at "$plan_gate") || bail "initial progress"
		sess_say progress "SELECT pg_advisory_unlock($plan_gate);"
		final=$(progress_at "$done_gate") || bail "final progress"
		sess_close progress
		check "the same build finishes exactly the selected blocks" test "$initial" = "${final%%|*}|$selected|0" -a "$final" = "${initial%%|*}|$selected|$selected"
	fi
	if ((gate_id)); then
		wait_for "locate_waiting ranges $gate_id" 20 || bail "lookup gate"
		if [[ $mode == cancel ]]; then
			out=$(sql ranges "SELECT pg_cancel_backend(pid) FROM pg_locks WHERE locktype='advisory' AND objid=$gate_id AND NOT granted")
			check "cancel validation" test "$out" = t
			sess_close build
			sess_close change
			check "canceled command releases the plan file" test "$(sql ranges 'SELECT count(*) FROM pg_ls_tmpdir()')" = 0
			sql ranges "DROP TABLE slab" >/dev/null || bail "cancel cleanup"
			return
		fi
		out=$(sql ranges "SELECT sift._test_f2_slab_flush('slab_col',1,NULL)") || bail "flush"
		check "flush during validation" test "$out" = t
		changed=1
		sess_close change
	fi
	sess_close build
	grep -qx finished "$D/build.out" || bail "slab CIC: $(tail -15 "$D/build.out")"
	stats=$(grep -E 'sift (concurrent validation|validation (slabs|plan|store|usage|candidates)):' "$D/build.out")
	diag "format=$version mode=$mode heads=$heads workers=$workers blocks=$pages $stats"
	check "actual workers and missing roots" grep -q "sift concurrent validation: $workers parallel workers, .*, $missing missing inserted" <<<"$stats"
	check "one page per stable head and bounded snapshot membership" membership_ok <<<"$stats"
	check "bounded plan and queues" grep -q "windows=$windows words=$words capacity=4 queues=$((workers*16384)) store_kb=$((workers ? 256 : 0)) claimed=$words completed=$selected selected=$selected " <<<"$stats"
	check "validation stays inside maintenance memory" awk -F'reserved=| budget=' '/validation plan:/ {ok = $2 > 0 && $2 <= $3 && $3 == 1048576} END {exit !ok}' <<<"$stats"
	if ((workers)); then
		check "leader store fits its child budget" awk -v spill="$spill" -F'peak=| spill=' '/validation store:/ {ok = $2 > 0 && $2 <= 262144 && $3 == spill} END {exit !ok}' <<<"$stats"
	fi
	slab_parity
	sql ranges "DROP TABLE slab" >/dev/null || bail "drop"
}

for workers in 0 2; do
	for heads in 4 16 64; do validate_slabs "$heads" "$workers" 64 1; done
	validate_slabs 4 "$workers" 256 1
	validate_slabs 4 "$workers" 257 2
	validate_slabs 4 "$workers" 1024 4
done
validate_slabs 4 2 1024 4 store
validate_slabs 4 0 257 2 visible
validate_slabs 4 0 64 1 flush
validate_slabs 4 0 257 2 cancel
validate_slabs 4 2 64 1 stable 2.0
finish
