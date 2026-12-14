#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP requires Format 2 testing'; exit 0; fi

plan 38
node_init bp 0 "autovacuum = off
min_parallel_table_scan_size = 0
max_parallel_workers = 2
maintenance_work_mem = '16MB'"
d=$(dir bp)
sed -i.bak '/^sift.progress_notices = off$/d' "$d/data/postgresql.conf"
node_start bp || bail "start failed"
sql bp <<'SQL' || bail "fixture failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE groups (tenant int, grp int, PRIMARY KEY(tenant,grp));
INSERT INTO groups SELECT i,i%64 FROM generate_series(0,127) i;
CREATE TABLE facts AS SELECT i id, i%64 grp, date '2020-01-01'+i%30 stamp, i%100 val, 'sample '||i body,
	(SELECT string_agg(md5((i*8+j)::text),'' ORDER BY j) FROM generate_series(1,8) j) payload
FROM generate_series(1,8192) i;
VACUUM (FREEZE,ANALYZE) facts,groups;
SQL
check "compiled default is on" test "$(sql bp "LOAD 'pg_sift'" "RESET sift.progress_notices" "SHOW sift.progress_notices")" = on

parked() {
	[[ $(sql bp "SELECT count(*) FROM pg_locks WHERE locktype='advisory' AND classid=20983 AND objid=$1 AND NOT granted") == 1 ]]
}
build_index() {
	local name=$1 ddl=$2 keys="32 $3 35" key phase snapshot notices unique= budget=16MB
	local label done total bytes spills temp launched
	if [[ $name == staged ]]; then unique=UNIQUE; budget=1MB; fi
	sess_open bp gates
	for key in $keys; do sess_say gates "SELECT pg_advisory_lock(20983,$key);"; done
	sess_say gates "\echo ready"
	wait_for "grep -qx ready '$d/gates.out'" 15 || bail "gates unavailable"
	sess_open bp build
	sess_say build "\set ON_ERROR_STOP on"
	sess_say build "LOAD 'pg_sift'; SET sift.progress_notices=on; SET sift.test_progress_gate=10;
		SET max_parallel_maintenance_workers=$workers; SET sift.test_run_docs=128; SET sift.test_merge_fanin=3;
		SET sift.test_limits='f2_granule_rows=64,rowbuf_rows=1024,scope_build_mem_min=1048576';
		SET maintenance_work_mem='$budget'; CREATE $unique INDEX $name ON facts USING $ddl;"
	for key in $keys; do
		wait_for "parked $key" 15 || bail "$name gate $key: $(tail -5 "$d/build.out")"
		case $key in
			32) phase=scan ;;
			33) phase=spill_merge ;;
			34) phase=summaries ;;
			35) phase=write ;;
		esac
		snapshot=$(sql bp "SELECT phase,segments_done,segments_total,bytes_written,spills,temp_bytes FROM sift.progress WHERE job='build'")
		diag "$workers $name $snapshot"
		IFS='|' read -r label done total bytes spills temp <<<"$snapshot"
		[[ $label == "$phase" ]] || bail "expected $phase"
		if [[ $phase == scan ]]; then
			[[ $done == 8192 && $total == 8192 ]] || bail "$name scan count"
			launched=$(sql bp "SELECT launched FROM sift.resource_usage() WHERE source='live' AND scope='aggregate' AND resource_id='rows.done'")
			check "$name scan with $workers workers" test "$launched" = "$workers"
		elif [[ $phase == write ]]; then
			check "$name finished writing" test "$done" -gt 0 -a "$done" = "$total" -a "$bytes" -gt 0
			if [[ $name == staged || ( $name == search && $workers == 0 ) ]]; then
				check "spills remain visible during write" test "$spills" -gt 0 -a "$temp" -gt 0
			fi
		else
			[[ $done -gt 0 && $done == "$total" ]] || bail "$name $phase count"
		fi
		sess_say gates "SELECT pg_advisory_unlock(20983,$key);"
	done
	sess_close build || bail "build failed"
	sess_close gates
	notices=$(grep "NOTICE:  sift: $name build:" "$d/build.out")
	check "$name one notice per transition and completion" awk '
		NR == 1 {ok = /starting (setup|scan)$/; prev = $NF; next}
		/scan done/ {rows = /8,192 rows/}
		{ok = ok && $5 == prev && $6 == "done" && /[0-9] ?(ms|s)\);/; prev = $NF}
		END {exit !(ok && rows && NR >= 4 && /finished .*written, .* total\)$/)}
	' <<<"$notices"
}
for workers in 0 2; do
	middle=34; if ((workers)); then middle="33 34"; fi
	sql bp "ALTER TABLE facts SET (parallel_workers=$workers)"
	build_index base "sift_col(id,grp,stamp,val) WITH (key_order='id',preagg='off')" ""
	build_index summary "sift_preagg(grp) INCLUDE(val) WITH (granularity='granule',refresh='manual')" 34
	build_index rollup "sift_scope(grp,stamp) WITH (pairs='groups(grp,tenant) using groups_pkey',measures='val',refresh='manual')" "$middle"
	build_index search "sift(body)" 33
	maint=$(sql bp "SET client_min_messages=notice" "SELECT NOT busy FROM sift.maintain('summary')" 2>&1) || bail "$maint"
	check "maintenance completes with $workers workers configured" grep -Eq 'sift: summary rollup: .*finished' <<<"$maint"
	sql bp "DROP INDEX search,rollup,summary,base"
	build_index staged "sift_col(id) INCLUDE(payload) WITH (key_order='id',preagg='off')" 33
	sql bp "DROP INDEX staged"
done
quiet=$(sql bp "SET client_min_messages=notice" "SET sift.progress_notices=off" "CREATE INDEX quiet ON facts USING sift(body)" "REINDEX INDEX quiet" 2>&1) || bail "$quiet"
check "off silences both commands" test "${quiet//sift: quiet build:/}" = "$quiet"
rebuild=$(sql bp "SET client_min_messages=notice" "REINDEX INDEX quiet" 2>&1) || bail "$rebuild"
check "reindex reports completion" grep -Eq 'sift: quiet build: .*finished .*written, .* total' <<<"$rebuild"
node_stop bp
