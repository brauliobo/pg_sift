#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# Worker-wide RssAnon envelope enforcement and maintenance RSS/release telemetry:
# 1. Repeated burst allocations under a tight maintenance_work_mem trigger trims,
#    keep RssAnon bounded across bursts, and update sift_internal.maint_rss().
# 2. Background maintenance workers running repeated quanta record RSS checks
#    and bounded peak RSS in sift_internal.maint_rss().
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires SIFT_TESTING=1'
	exit 0
fi

plan 5

node_init rss 0 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = on
sift.max_maint_workers = 1
sift.maintenance_naptime = 100
maintenance_work_mem = '8MB'
log_min_messages = debug1"
node_start rss || bail "start failed"

sql rss "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "setup failed"

# 1. Deterministic envelope probe across 5 repeated 8 MB bursts with 4 MB budget.
out=$(sql rss <<'SQL'
SET maintenance_work_mem = '4MB';
WITH rounds AS (
	SELECT r, p.*
	FROM generate_series(1, 5) r,
		 LATERAL sift._test_maint_rss_probe(8192 + (r * 0)) p
)
SELECT count(*) FILTER (WHERE trimmed) AS trims,
	   bool_and(rss_after <= rss_before) AS non_increasing,
	   max(rss_after) - min(rss_after) AS rss_drift,
	   min(budget) AS budget_bytes
FROM rounds;
SQL
) || bail "probe failed: $out"
IFS='|' read -r trims non_inc rss_drift budget_bytes <<<"$out"
check "all 5 bursts trigger worker envelope trim with 4MB budget" \
	test "$trims|$non_inc|$budget_bytes" == "5|t|4194304"
check "RssAnon stays bounded without monotonic growth across repeated bursts" \
	test "$rss_drift" -lt 16777216

# 2. Telemetry accurately reports checks, trims, budget, and peak RSS.
out=$(sql rss "SELECT checks, trim_count, released_bytes, peak_rss_bytes, last_rss_before, last_rss_after, last_budget_bytes FROM sift_internal.maint_rss()") || bail "maint_rss failed"
IFS='|' read -r checks trim_cnt released peak_rss last_bef last_aft last_bud <<<"$out"
check "sift_internal.maint_rss reports checks, trims, and peak RSS after bursts" \
	test "$((checks >= 5 && trim_cnt >= 5 && peak_rss > 0 && last_bef >= last_aft && last_bud == 4194304))" == "1"

# 3. Real background maintenance worker draining multiple quanta updates maint_rss().
checks_before=$checks
sql rss "CREATE TABLE items (id int, grp int, val int) USING sift_table" >/dev/null || bail "create table failed"
for i in 1 2 3; do
	sql rss "INSERT INTO items SELECT g + ($i * 10000), g % 16, g FROM generate_series(1, 2000) g" \
		"SELECT sift._test_maint_enqueue('items'::regclass::oid, 3)" >/dev/null || bail "enqueue $i failed"
done
wait_for "[[ \$(sql rss 'SELECT pending FROM sift._test_maint_stats()') == 0 ]]" 30
out=$(sql rss "SELECT checks, peak_rss_bytes FROM sift_internal.maint_rss()") || bail "maint_rss after bgworker failed"
IFS='|' read -r checks_after peak_after <<<"$out"
check "background maintenance worker runs RSS envelope checks at quantum boundaries" \
	test "$((checks_after > checks_before))" == "1"
check "background worker peak RSS telemetry is populated and positive" \
	test "$((peak_after > 0))" == "1"

finish
