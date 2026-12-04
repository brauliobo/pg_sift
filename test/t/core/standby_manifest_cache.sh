#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 4
if [[ ${SIFT_FORMAT:-2} == 1 ]]; then
	skip 4 "the format has no shared manifest"
	finish
fi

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
	"CREATE INDEX facts_idx ON facts USING sift_col (tenant_id, counter_a)" >/dev/null || bail "setup failed"

node_clone primary standby 1 "restore_command = 'test -f $available/%f && cp $available/%f %p'
wal_retrieve_retry_interval = '100ms'"
mkdir -p "$available"
echo "primary_conninfo = ''" >>"$(dir standby)/data/postgresql.auto.conf"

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
finish
