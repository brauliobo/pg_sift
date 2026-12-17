#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing only'; exit 0; fi
plan 2
node_init sw 0 "autovacuum = off
sift.async_maintenance = off
min_parallel_table_scan_size = 0
max_parallel_workers = 2
max_parallel_maintenance_workers = 2
maintenance_work_mem = '64MB'"
node_start sw || bail "start failed"
sql sw <<'SQL' || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE links(member_id int,group_id int,PRIMARY KEY(member_id,group_id));
INSERT INTO links SELECT m,(m*31)%2048 FROM generate_series(0,4095)m;
CREATE TABLE facts WITH (parallel_workers=2) AS
SELECT i id,i%4096 member_id,date '2024-01-01'+(i*7)%365 stamp,i%17 kind,i%101 val FROM generate_series(1,65536)i;
VACUUM (FREEZE,ANALYZE) facts,links;
SET max_parallel_maintenance_workers=0;
CREATE INDEX facts_col ON facts USING sift_col(id,member_id,stamp,kind,val)
 WITH(key_order='member_id,stamp',preagg='off',track_changes='ctid');
SQL
sess_open sw observer
sess_say observer "SELECT pg_advisory_lock(20983,33),pg_advisory_lock(20983,34);" "\echo ready"
wait_for "grep -qx ready '$(dir sw)/observer.out'" 10 || bail "observer unavailable"
sess_open sw build
sess_say build "\set ON_ERROR_STOP on"
sess_say build "SET log_temp_files=0; SET sift.test_progress_gate=10;
 CREATE INDEX facts_scope ON facts USING sift_scope(member_id,stamp)
 WITH(base='facts_col',pairs='links(member_id,group_id)',measures='val',dims='kind',refresh='manual');"
parked() {
	[[ $(sql sw "SELECT count(*) FROM pg_locks
		WHERE locktype='advisory' AND classid=20983 AND objid=33 AND NOT granted") == 1 ]]
}
wait_for parked 10 || bail "merge gate unavailable"
sess_say observer "$(cat <<'SQL'
SET statement_timeout='15s';
DO $$
DECLARE r record; seen int := 0; partial int := 0;
BEGIN
	PERFORM pg_advisory_unlock(20983,33);
	LOOP
		SELECT segments_done,segments_total INTO r FROM sift.progress WHERE job='build' AND phase='summaries';
		CONTINUE WHEN NOT FOUND;
		seen := seen+1;
		EXIT WHEN r.segments_done=r.segments_total;
		IF r.segments_done>0 THEN partial := partial+1; END IF;
	END LOOP;
	PERFORM pg_advisory_unlock(20983,34);
	PERFORM set_config('probe.samples',concat_ws('|',r.segments_total,seen,partial),false);
END $$;
SELECT current_setting('probe.samples');
SQL
)"
sess_close observer || bail "progress sampling failed"
sess_close build || bail "scope build failed"
IFS='|' read -r goal seen partial < <(tail -1 "$(dir sw)/observer.out")
((goal > 1 && seen > 1)) || bail "missing multi-range summary phase"
diag "summaries ranges=$goal observations=$seen intermediate=$partial"
check "summaries publish intermediate range counts" test "$partial" -gt 0
sizes=$(sql sw "SELECT pg_relation_size('facts_col'),pg_relation_size('facts_scope'),bytes
	FROM sift.scope_stats('facts_scope')") || bail "scope sizes unavailable"
IFS='|' read -r base idx packed <<<"$sizes"
temp=$(node_log sw | awk '/temporary file: .*size [0-9]+$/ {total+=$NF} END {print total+0}')
diag "temp=$temp scope=$idx packed=$packed base=$base"
check "parallel temp writes stay within three scope images" test "$temp" -le "$((3*idx))"
finish
