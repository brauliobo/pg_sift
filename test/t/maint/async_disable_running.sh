#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/lifecycle.bash"

refresh_start
reload_async() {
	sql life "ALTER SYSTEM SET sift.async_maintenance = $1" "SELECT pg_reload_conf()" >/dev/null || bail "reload"
	wait_for "[[ \$(sql life 'SHOW sift.async_maintenance') == $1 ]]" 10 || bail "configuration"
}
reload_async off
gate_release
exited() { [[ $(sql life "SELECT count(*) FROM pg_stat_activity WHERE pid=$worker") == 0 ]]; }
check "active worker exits" wait_for exited 10
check "no failure recorded" test "$(sql life "SELECT maint_failures FROM sift.status('totals')")" = 0
check "the interrupted claim stays queued" test "$(sql life "SELECT job,queued FROM sift_internal.maint_queue()
	WHERE relation='totals'::regclass")" = "derived_refresh|t"
reload_async on
check_yield
refresh_check
finish
