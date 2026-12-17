#!/usr/bin/env bash
# Standby parity and runtime capability readiness under both shared_preload_libraries ON and OFF:
# verifies runtime_capabilities(), health checks (no false maint_workers_starved on standbys),
# and exact query/verify parity across base sift_col and derived sift_preagg + sift_proj indexes.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

ROWS=$(knob SIFT_RC9_PARITY_ROWS 20000 10000)
plan 10

run_case() {
	local mode=$1 p=$2 s=$3 pport=$4 sport=$5 preload_line=""
	local want_preload="f" want_missing="t"
	if [[ $mode == on ]]; then
		preload_line="shared_preload_libraries = 'pg_sift'"
		want_preload="t"
		want_missing="f"
	fi

	node_init "$p" "$pport" "wal_level = replica
max_wal_senders = 4
wal_keep_size = 128MB
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off
$preload_line"
	node_start "$p" || bail "$mode: primary start failed"

	sql "$p" "CREATE EXTENSION pg_sift" \
		"CREATE TABLE facts (id int PRIMARY KEY, grp int NOT NULL, val int NOT NULL)" \
		"INSERT INTO facts SELECT g, g % 8, (g % 50) + 1 FROM generate_series(1, $ROWS) g" \
		"VACUUM (FREEZE, ANALYZE) facts" \
		"CREATE INDEX facts_col ON facts USING sift_col (id, grp, val) WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid')" \
		"CREATE INDEX facts_pa ON facts USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'granule', refresh = 'manual')" \
		"CREATE INDEX facts_proj ON facts USING sift_proj (grp, id) WITH (include = 'explicit', refresh = 'manual')" >/dev/null || bail "$mode: setup failed"

	node_clone "$p" "$s" "$sport" "$preload_line"
	node_start "$s" || bail "$mode: standby start failed"
	catchup "$p" "$s" || bail "$mode: initial catchup failed"

	out=$(sql "$p" "SELECT shared_preloaded, custom_wal_rmgr, in_recovery FROM sift_internal.runtime_capabilities()")
	check "preload=$mode: primary runtime_capabilities matches" test "$out" == "$want_preload|$want_preload|f"

	out=$(sql "$s" "SELECT shared_preloaded, custom_wal_rmgr, in_recovery FROM sift_internal.runtime_capabilities()")
	check "preload=$mode: standby runtime_capabilities matches" test "$out" == "$want_preload|$want_preload|t"

	out=$(sql "$p" "SELECT EXISTS (SELECT 1 FROM sift.health() WHERE check_name = 'shared_preload_missing')")
	check "preload=$mode: primary shared_preload_missing matches runtime preload" test "$out" == "$want_missing"

	out=$(sql "$s" "SELECT EXISTS (SELECT 1 FROM sift.health() WHERE check_name = 'maint_workers_starved')")
	check "preload=$mode: standby never reports false maint_workers_starved" test "$out" == "f"

	# Mutate base + refresh derived indexes, replicate to standby, verify exact parity and check cleanliness.
	sql "$p" \
		"DELETE FROM facts WHERE id % 17 = 0" \
		"INSERT INTO facts SELECT g, g % 8, (g % 50) + 1 FROM generate_series($((ROWS + 1)), $((ROWS + 500))) g" \
		"VACUUM facts" \
		"SELECT * FROM sift.maintain('facts_pa')" \
		"SELECT * FROM sift.maintain('facts_proj')" >/dev/null || bail "$mode: dml+maintain failed"
	catchup "$p" "$s" || bail "$mode: post-dml catchup failed"

	local q_agg="SET sift.enable_agg = on; SET sift.agg_force = on; SELECT string_agg(grp || ':' || s, ',' ORDER BY grp) FROM (SELECT grp, sum(val) AS s FROM facts GROUP BY grp) q"
	local q_proj="SET enable_seqscan = off; SELECT count(*), sum(id) FROM facts WHERE grp = 3"
	local pa_p pa_s pr_p pr_s v_s chk_s
	pa_p=$(sql "$p" "$q_agg")
	pa_s=$(sql "$s" "$q_agg")
	pr_p=$(sql "$p" "$q_proj")
	pr_s=$(sql "$s" "$q_proj")
	v_s=$(sql "$s" "SELECT sift.verify('facts_col')" 2>&1)
	chk_s=$(sql "$s" "SELECT count(*) FROM sift.check('facts_pa', true)" "SELECT count(*) FROM sift.check('facts_proj', true)")
	out="agg=$pa_p/$pa_s proj=$pr_p/$pr_s verify=$v_s chk=$chk_s"
	check "preload=$mode: standby matches primary across preagg, proj, and verify/check" \
		test "$pa_p" == "$pa_s" -a "$pr_p" == "$pr_s" -a -z "$v_s" -a "$chk_s" == $'0\n0'

	node_stop "$s"
	node_stop "$p"
}

run_case on  p_on  s_on  2 3
run_case off p_off s_off 4 5

finish
