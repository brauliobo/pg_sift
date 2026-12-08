#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 7

archive=$(dir primary)/archive
available=$(dir standby)/archive
node_init primary 0 "autovacuum = off
archive_mode = on
archive_command = 'cp %p $archive/%f'"
mkdir -p "$archive"
node_start primary || bail "primary start failed"
sql primary "CREATE EXTENSION pg_sift" \
	"CREATE TABLE facts (id int, tenant_id int, counter_a int)" \
	"INSERT INTO facts SELECT g, g % 4, g FROM generate_series(1, 128) g" \
	"CREATE INDEX facts_idx ON facts USING sift_col (tenant_id, counter_a)" \
	"CREATE TABLE facts_tbl (id int, v int) USING sift_table" \
	"INSERT INTO facts_tbl VALUES (1, 1)" \
	"CREATE TABLE facts_bm (id int, body text)" \
	"INSERT INTO facts_bm VALUES (1, 'wire standby')" \
	"CREATE INDEX facts_bm_idx ON facts_bm USING sift (body)" >/dev/null || bail "setup failed"

node_clone primary standby 1 "restore_command = 'test -f $available/%f && cp $available/%f %p'
wal_retrieve_retry_interval = '100ms'"
mkdir -p "$available"
echo "primary_conninfo = ''" >>"$(dir standby)/data/postgresql.auto.conf"

if [[ ${SIFT_FORMAT:-2} == 1 ]]; then
	node_stop primary
	node_start standby || bail "standby start failed"
	skip 4 "the format has no shared manifest"
else
	query="SELECT sum(counter_a) FROM facts WHERE tenant_id = 0"
	before=$(sql primary "$query")
	sql primary "INSERT INTO facts VALUES (129, 0, 129)" "VACUUM facts" >/dev/null || bail "update failed"
	after=$(sql primary "$query")
	lsn=$(sql primary "SELECT pg_current_wal_insert_lsn()")
	wal=$(sql primary "SELECT pg_walfile_name('$lsn')")
	sql primary "SELECT pg_switch_wal()" >/dev/null
	wait_for '[[ -f $archive/$wal ]]' 30 || bail "WAL was not archived"
	node_stop primary
	node_start standby || bail "standby start failed"

	read_facts() {
		sql standby "SET work_mem = '1MB'" "SET sift.enable_agg = on" "SET seq_page_cost = 1000" "$query"
	}
	read_facts >/dev/null || bail "first read failed"
	out=$(read_facts)
	check "a fresh standby backend reads the expected rows" test "$out" == "$before"
	cached="SELECT shm_manifest_cached AND shm_manifest_bytes BETWEEN 1 AND 65536 AND shm_hit_pct > 50 FROM sift.status('facts_idx')"
	out=$(sql standby "$cached")
	check "a fresh backend reuses the shared snapshot" test "$out" == t
	bypassed=$(sql standby "SELECT standby_bypassed > 0 FROM sift.cache_stats('shared') WHERE name = 'manifest'")
	check "the reads that skip the registry in recovery are counted in the manifest pool" test "$bypassed" == t

	mv "$archive"/* "$available/"
	replayed() {
		[[ $(sql standby "SELECT pg_last_wal_replay_lsn() >= '$lsn'") == t ]]
	}
	wait_for replayed 30 || bail "standby did not catch up"
	read_facts >/dev/null || bail "refresh failed"
	out=$(read_facts)
	check "replay advances the shared snapshot and readers see the new rows" test "$out" == "$after" -a "$(sql standby "$cached")" = t
fi

node_promote standby >/dev/null || bail "promote failed"
wait_for '[[ $(sql standby "SELECT pg_is_in_recovery()") == f ]]' 30 || bail "standby stayed in recovery"
sql standby "INSERT INTO facts VALUES (130, 0, 130)" \
	"INSERT INTO facts_tbl VALUES (2, 2)" \
	"INSERT INTO facts_bm VALUES (2, 'wire promoted')" >/dev/null || bail "insert after promote failed"
check "sift.health() has no errors after standby promotion and insert" \
	test "$(sql standby "SELECT count(*) FROM sift.health() WHERE severity = 'error'")" == 0

if [[ -n ${SIFT_TESTING:-} ]]; then
	node_stop standby
	node_conf standby "sift.test_dsm_fail = 'sift_maint'"
	node_start standby || bail "standby restart failed"
	out=$(sql standby "SET sift.async_maintenance = on" \
		"SELECT count(*) FILTER (WHERE severity = 'error') || '|' || count(*) FILTER (WHERE check_name = 'maint_workers_starved') FROM sift.health()" \
		"SELECT count(*) >= 0 FROM sift.status()" \
		"SELECT count(*) >= 0 FROM sift.activity()" | tr '\n' ' ')
	check "sift.health(), status() and activity() survive unavailable sift_maint DSM" test "$out" == "0|1 t t "
	out=$(sql standby "SELECT workers_active || '|' || workers_max FROM sift_internal.maint_pacer()")
	check "maint_pacer() reports 0 active and 0 max workers when sift_maint DSM is unavailable" test "$out" == "0|0"
else
	skip 2 "needs pg_sift_test"
fi
finish
