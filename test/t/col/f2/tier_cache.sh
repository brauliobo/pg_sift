#!/usr/bin/env bash
# The local cache of a tiered table is ephemeral: a base backup does not carry it, and a session that opens it removes the temporary files of dead backends only, never the one a live backend is writing.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 9
node_init tk 6 "autovacuum = off"
node_start tk || bail "start failed"
STORE=$(dir tk)/store
sql tk "CREATE EXTENSION pg_sift" "CREATE TABLE ev (id int8, ts timestamp NOT NULL, v int, pad text) USING sift_table" \
	"INSERT INTO ev SELECT i, timestamp '2020-01-01' + i * interval '1 hour', i % 100, md5(i::text) FROM generate_series(1, 5000) i" "VACUUM (FREEZE) ev" \
	"SELECT sift.set_tier_policy('ev', 'file://$STORE', '30 days')" "VACUUM ev" >/dev/null || bail "setup failed"
sql tk "SELECT sum(v), sum(length(pad)) FROM ev" >/dev/null
chunks() { find "$1" -name '*.chk' | wc -l; }
check "a read of the tiered part fills the cache" test "$(chunks "$(dir tk)/data")" -gt 0

BAK=$(dir tk)/backup
pg_basebackup -D "$BAK" -h "$(dir tk)/sock" -p "$(port tk)" -U postgres -X fetch -c fast >/dev/null 2>&1
check "a base backup holds no chunk of the cache" test -f "$BAK/PG_VERSION" -a "$(chunks "$BAK")" == 0

CACHE=$(dirname "$(find "$(dir tk)/data" -name '*.chk' | head -1)")
tail -f /dev/null &
LIVE=$!
true &
DEAD=$!
wait $DEAD
touch "$CACHE/c.0123456789abcdef.tmp.$LIVE.1" "$CACHE/c.fedcba9876543210.tmp.$DEAD.1"
sql tk "SELECT sum(v), sum(length(pad)) FROM ev" >/dev/null
check "the temporary file of a live backend stays" test -f "$CACHE/c.0123456789abcdef.tmp.$LIVE.1"
check "the temporary file of a dead one goes" test ! -e "$CACHE/c.fedcba9876543210.tmp.$DEAD.1"
kill $LIVE
wait $LIVE 2>/dev/null
ROOT=$(dirname "$CACHE")
node_stop tk
mv "$ROOT" "$(dir tk)/saved"
node_start tk || bail "restart failed"
mv "$(dir tk)/saved" "$ROOT"
sql tk "CREATE FUNCTION batch_hits(regclass, boolean) RETURNS bigint AS 'pg_sift', 'sift_test_tier_batch' LANGUAGE C STRICT" >/dev/null
check "surviving chunks are in the shared index on the first read" test "$(sql tk "SELECT batch_hits('ev', true)")" == 1

SCOPE=$(dirname "$(find "$STORE" -name '*.siftpart' -print -quit)")
touch "$SCOPE"/partial-{1..257}
ORPHAN="$SCOPE/n1-p77-g77.siftpart"
touch "$ORPHAN" "$ORPHAN.orphan-invalid"
sess_open tk gate
sess_say gate "SELECT pg_advisory_lock($((7000 + $(phase SIFT_F2_GATE_TIER)))); SELECT 'locked';"
wait_for "grep -q locked $(dir tk)/gate.out" 30 || bail "gate did not lock"
sess_open tk sweep
sess_say sweep "SET application_name = 'tier_sweep'; SET sift.test_phase_gate = 7000; VACUUM ev; SELECT 'done';"
listing() { [[ $(sql tk "SELECT count(*) FROM pg_stat_activity WHERE application_name = 'tier_sweep' AND wait_event = 'advisory'") == 1 ]]; }
wait_for listing 30 || bail "sweep did not reach listing"
check "listing objects leaves the maintenance lock free" test "$(sql tk "SELECT count(*) FROM pg_locks JOIN pg_stat_activity USING (pid) WHERE application_name = 'tier_sweep' AND relation = 'ev'::regclass AND page = -2048 AND granted")" == 0
sess_close gate
wait_for "grep -q done $(dir tk)/sweep.out" 30 || bail "sweep failed"
sess_close sweep
check "the directory cursor resumes until every partial upload is gone" test -z "$(find "$SCOPE" -name 'partial-*' -print -quit)"
check "a malformed marker does not bypass the grace period" test -f "$ORPHAN" -a ! -e "$ORPHAN.orphan-invalid" -a "$(find "$SCOPE" -name 'n1-p77-g77.siftpart.orphan-*' | wc -l)" == 1
check "sift.check finds the table sound" test "$(sql tk "SELECT count(*) FROM sift.check('ev')")" == 0

finish
