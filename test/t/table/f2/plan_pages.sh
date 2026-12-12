#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test' >&2; exit 0; }

done_testing
node_init pages 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_parallel_maintenance_workers = 0
max_parallel_workers_per_gather = 0
work_mem = '512kB'
maintenance_work_mem = '8MB'"
node_start pages || bail "start failed"
sql pages <<'SQL' || bail "setup failed"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE FUNCTION measure(regclass, text) RETURNS bigint AS 'pg_sift', 'sift_test_tbl_par_scan' LANGUAGE C STRICT;
CREATE FUNCTION pages(regclass, int DEFAULT 262144) RETURNS text AS 'pg_sift', 'sift_test_plan_pages' LANGUAGE C STRICT;
CREATE FUNCTION too_small(rel regclass, bytes int) RETURNS bool LANGUAGE plpgsql AS $$
BEGIN
	PERFORM pages(rel, bytes);
	RETURN false;
EXCEPTION WHEN program_limit_exceeded THEN
	RETURN true;
END $$;
SQL

check_pages() {
	local n=$1 provider=$2 rows=$1 rel=facts storage= setup= index= out
	if [[ $provider == table ]]; then
		storage='USING sift_table'
		setup="DO \$\$ BEGIN PERFORM sift.table_set_option('facts','key_order','d,id'); PERFORM sift.table_set_option('facts','time_slice','1 day'); END \$\$;"
	else
		rel=facts_col
		index="CREATE INDEX facts_col ON facts USING sift_col (d, id, v) WITH (key_order='d,id', time_slice='1 day', preagg='off');"
	fi
	out=$(sql pages <<SQL
SET sift.enable_scan = off;
SET sift.enable_agg = off;
SET sift.test_limits = 'f2_granule_rows=64';
CREATE TABLE facts (id int, d date, v int) $storage WITH (autovacuum_enabled=false);
$setup
INSERT INTO facts SELECT i, date '2001-01-01' + i, i % 97 FROM generate_series(1, $rows) i;
VACUUM (FREEZE, ANALYZE) facts;
$index
SELECT count(*), sum(rows), sum(granules), max(granules) FROM sift.parts('$rel');
BEGIN;
SELECT pages('$rel');
DELETE FROM facts WHERE id IN (411, 402, 391, 7);
SAVEPOINT s;
DELETE FROM facts WHERE id BETWEEN 50 AND 305;
SELECT measure('facts', 'plan_window') AS bytes \gset
SELECT too_small('$rel', :bytes - 1);
SELECT pages('$rel');
ROLLBACK TO s;
SELECT pages('$rel');
SELECT pages('$rel', :bytes);
SELECT measure('facts', 'plan_peak') BETWEEN 1 AND 65536;
ROLLBACK;
SELECT count(*) FROM sift.check('$rel');
DROP TABLE facts;
SQL
	) || bail "read $n $provider parts"
	check "$n one-granule $provider parts, staged deletes across pages, rollback and rescan" test "$out" = "$n|$rows|$n|1
$n refs $n granules 0 staged $rows rows
t
$n refs $n granules 260 staged $((rows-260)) rows
$n refs $n granules 4 staged $((rows-4)) rows
$n refs $n granules 4 staged $((rows-4)) rows
t
0"
}

for n in 512 2048 8192; do
	check_pages "$n" column
	check_pages "$n" table
done

sql pages "CREATE TABLE scan_cancel (id int) USING sift_table" \
	"INSERT INTO scan_cancel SELECT generate_series(1,4096)" \
	"VACUUM (FREEZE) scan_cancel" >/dev/null || bail "scan setup failed"
gate=7800
tap_tx_hold pages gate "SELECT pg_advisory_lock($((gate + $(phase SIFT_F2_GATE_SCAN_VIEW))))"
log="$(dir pages)/cancel.out"
sql pages "SET application_name = 'scan_cancel'" "SET sift.enable_agg = off" "SET sift.enable_scan = off" \
	"SET sift.test_phase_gate = $gate" "SELECT count(*) FROM scan_cancel" >"$log" 2>&1 &
reader=$!
tap_tx_wait_blocked pages || bail "scan did not reach its snapshot"
check "cancel a scan at its protected root" test "$(sql pages "SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE application_name = 'scan_cancel'")" = t
if wait "$reader"; then bail "scan was not cancelled"; fi
tap_tx_release gate
check "scan cancelled by request" grep -q 'canceling statement due to user request' "$log"
check "new scan and check after cancellation" test "$(sql pages 'VACUUM (FREEZE) scan_cancel' \
	"SELECT count(*), sum(id), (SELECT count(*) FROM sift.check('scan_cancel')) FROM scan_cancel")" = '4096|8390656|0'
