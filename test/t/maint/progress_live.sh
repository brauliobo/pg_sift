#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/lifecycle.bash"

refresh_start
gate_advance SIFT_TEST_PHASE_DERIVED_PART
check "one dirty part published its progress" test "$(sql life "SELECT job,phase,done,total,wal_bytes>0
	FROM sift_internal.maint_queue() WHERE pid=$worker AND relation='totals'::regclass")" = 'derived_refresh|preagg|1|1|t'
check "scan counts rows independently of parts" test "$(sql life "SELECT job,phase,segments_done,
	segments_total=(SELECT count(*) FROM facts) FROM sift.progress WHERE pid=$worker")" = 'rollup|scan|8192|t'
gate_release
refresh_check
check "progress retires" test "$(sql life "SELECT count(*) FROM sift.progress WHERE pid=$worker")" = 0
finish
