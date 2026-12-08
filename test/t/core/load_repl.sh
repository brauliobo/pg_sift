#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# The replication suite of the load gate (scripts/load/run.py --suite repl, scripts/load/suites/repl.py): a hot standby read under the writes, VACUUM and maintenance of the
# primary, caught up, compared and promoted; and logical decoding of a sift_table to a subscriber through toasted bulk inserts, churn, TRUNCATE and changes of the publication;
# and the cases of Specs 118 to 120: a schema of every engine published to a subscriber read while it applies, index-only scans of the standby through VACUUM (FREEZE),
# and a standby promoted and then written, rewritten and decoded by a logical slot.
# A primary with wal_level logical and a hot standby; the case that promotes the standby clones a new one (restandby) for the case after it. One check a case; a case that
# names a finding (open=S107-NN) is a TODO while it fails and fails when it stops. Runs on Format 2.0 and Format 1.0, the release library and Assert-PG.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
. "$TAP_LIB/load.bash"

node_init lp 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
wal_level = logical
max_wal_senders = 8
max_replication_slots = 8
max_connections = 80
max_worker_processes = 24
sift.maintenance_naptime = 200
deadlock_timeout = '100ms'
max_standby_streaming_delay = '5s'
$LOAD_CONF"
node_start lp || bail "start failed"

standby() { node_clone lp ls 2 && node_start ls; }
# restandby: the leak check of the standby ls into LS_LEAKS (its log, its sanitizer reports and its shutdown, and the lines of its log the runner looks for beyond the
# leak rules, which the clone erases; the runner scans the file), its old slot dropped once its walsender has gone (60 s at most), and a new clone of lp
restandby() {
	node_leakcheck ls >>"$LS_LEAKS" 2>&1 || echo "leaked server state: the leak check of the standby ls failed before its clone" >>"$LS_LEAKS"
	grep -hE 'cache lookup failed|could not find block containing chunk|\[XX000\]' "$(dir ls)/postgres.log" >>"$LS_LEAKS"
	local n
	for n in $(seq 1200); do [[ $(sql lp "SELECT count(*) FROM pg_replication_slots WHERE slot_name = 'ls' AND active") == 0 ]] && break; sleep 0.05; done
	((n < 1200)) || echo "leaked server state: the walsender of the standby ls did not exit in 60 s" >>"$LS_LEAKS"
	sql lp "SELECT count(pg_drop_replication_slot(slot_name)) FROM pg_replication_slots WHERE slot_name = 'ls'" >/dev/null
	standby
}
standby || bail "the standby did not start"

sql lp "CREATE EXTENSION pg_sift;
	CREATE TABLE replay_col (grp int, v bigint);
	CREATE INDEX replay_col_ix ON replay_col USING sift_col (grp, v);
	INSERT INTO replay_col VALUES (1, 3);
	CREATE TABLE replay_bm25 (body text, v int);
	CREATE INDEX replay_bm25_ix ON replay_bm25 USING sift (body);
	INSERT INTO replay_bm25 VALUES ('sample text', 3);
	CREATE TABLE replay_table (v int) USING sift_table;
	CREATE INDEX replay_table_ix ON replay_table (v);
	INSERT INTO replay_table VALUES (3)" || bail "create index retirement fixtures"
sql ls "ALTER SYSTEM SET max_standby_streaming_delay = '-1'" "SELECT pg_reload_conf()" >/dev/null
standby_setting ls max_standby_streaming_delay -1 || bail "set the standby replay delay"
retirement_replay() {
	local state
	state=$(sql ls "SELECT CASE WHEN EXISTS (SELECT FROM pg_locks WHERE relation = '$heap'::regclass AND mode = 'AccessExclusiveLock' AND NOT granted)
		THEN 'waiting' WHEN pg_last_wal_replay_lsn() >= '$retirement_lsn' THEN 'replayed' END")
	[[ -z $state ]] || { retirement_state=$state; return 0; }
	return 1
}
retirement_waits_for_heap() {
	local heap=$1 index=$2 command=$3 index_oid retirement_lsn retirement_state
	index_oid=$(sql lp "SELECT '$index'::regclass::oid") || bail "get the retiring index OID"
	catchup lp ls || bail "the standby did not replay the retirement fixture"
	tap_tx_hold ls retirement "BEGIN; LOCK TABLE $heap IN ACCESS SHARE MODE"
	sql lp "$command $index" || bail "$command on the primary"
	retirement_lsn=$(sql lp 'SELECT pg_current_wal_insert_lsn()')
	wait_for retirement_replay 60 || bail "the standby did not reach the index retirement"
	check "$command $index waits for readers of the standby heap" test "$retirement_state" = waiting
	check "$command $index locks the standby heap before the index" test "$(sql ls "
		SELECT count(*) FROM pg_locks WHERE relation = $index_oid AND mode = 'AccessExclusiveLock'")" = 0
	tap_tx_release retirement
	catchup lp ls || bail "the standby did not finish replaying the index retirement"
}
for fixture in replay_col replay_bm25 replay_table; do
	retirement_waits_for_heap "$fixture" "${fixture}_ix" 'REINDEX INDEX CONCURRENTLY'
	retirement_waits_for_heap "$fixture" "${fixture}_ix" 'DROP INDEX CONCURRENTLY'
	check "the standby reads $fixture after dropping its index" test "$(sql ls "SELECT sum(v) FROM $fixture")" = 3
done
sql lp "CREATE TABLE replay_pairs (member int, tenant int, PRIMARY KEY (member, tenant));
	CREATE INDEX replay_pairs_tenant_ix ON replay_pairs (tenant);
	CREATE TABLE replay_facts (id int, member int, at date, amount int);
	CREATE INDEX replay_scope_ix ON replay_facts USING sift_col (id, member, at, amount)
		WITH (scope = 'tenant: member -> replay_pairs(member, tenant)');
	INSERT INTO replay_pairs VALUES (1, 2);
	INSERT INTO replay_facts VALUES (1, 1, '2026-01-01', 3)" || bail "create scope retirement fixture"
retirement_waits_for_heap replay_pairs replay_pairs_pkey 'REINDEX INDEX CONCURRENTLY'
retirement_waits_for_heap replay_pairs replay_pairs_tenant_ix 'DROP INDEX CONCURRENTLY'
check "the scope join reads correctly after standby btree retirement" test "$(sql ls "
	SELECT sum(amount) FROM replay_facts JOIN replay_pairs USING (member) WHERE tenant = 2")" = 3
sql ls "ALTER SYSTEM RESET max_standby_streaming_delay" "SELECT pg_reload_conf()" >/dev/null
standby_setting ls max_standby_streaming_delay 5s || bail "restore the standby replay delay"
sql lp "DROP TABLE replay_facts, replay_pairs, replay_col, replay_bm25, replay_table" || bail "drop index retirement fixtures"

export -f $(compgen -A function)
export TAPDIR TAP_SCRIPTS SIFT_PORT LS_LEAKS=$TAPDIR/ls.leaks
: >"$LS_LEAKS"
S=$(dir ls)
LOAD_SCALE=$(knob LOAD_SCALE 1 0.65) LOAD_STANDBY_HOST=$S/sock LOAD_STANDBY_PORT=$(port ls) LOAD_PROMOTE="pg_ctl -D '$S/data' -w promote >/dev/null" LOAD_RESTANDBY=". '$TAP_SCRIPTS/mem/leakcheck.sh'; restandby" \
	load_suite lp --suite repl --log "$S/postgres.log" --log "$LS_LEAKS"
done_testing
finish
