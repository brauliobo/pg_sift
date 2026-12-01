#!/usr/bin/env bash
# Coarse row-lock escalation scaling: 300 compatible coarse row locks on one unkeyed table
# must scale with MaxBackends + max_prepared_xacts and never abort with ERRCODE 53400.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 3
node_init es 1 "autovacuum = off
shared_preload_libraries = 'pg_sift'
max_prepared_transactions = 320
max_locks_per_transaction = 256
sift.async_maintenance = off
sift.test_create_format1 = off"
node_start es || bail "start failed"

sql es "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE items (id int, val int) USING sift_table WITH (autovacuum_enabled = false)" \
	"INSERT INTO items SELECT g, g FROM generate_series(1, 20) g" >/dev/null || bail "setup failed"

# Escalate 300 compatible FOR KEY SHARE coarse locks on the same unkeyed table via PREPARE TRANSACTION
out=$( {
	echo "SET sift.test_limits = 'rowlock_escalate_at=4';"
	for i in $(seq 1 300); do
		echo "BEGIN;"
		echo "SELECT count(*) FROM (SELECT 1 FROM items WHERE id <= 10 FOR KEY SHARE) s;"
		echo "PREPARE TRANSACTION 'es_$i';"
	done
} | sql es 2>&1 )
rc=$?
err53400=$(grep -c '53400\|too many concurrent coarse row locks' <<<"$out" || true)
check "300 compatible coarse locks succeed with 0 53400 errors" test "$rc" -eq 0 -a "$err53400" -eq 0

# A conflicting FOR UPDATE NOWAIT must still fail with 55P03 while the 300 are held
conflict=$(sql es "BEGIN; SELECT 1 FROM items WHERE id = 1 FOR UPDATE NOWAIT;" 2>&1 || true)
check "conflicting FOR UPDATE NOWAIT still blocked by coarse locks" grep -q "could not obtain lock on row" <<<"$conflict"

# Commit all 300 prepared transactions cleanly
commit_out=$( {
	for i in $(seq 1 300); do
		echo "COMMIT PREPARED 'es_$i';"
	done
} | sql es 2>&1 )
commit_rc=$?
check "all 300 prepared transactions commit cleanly" test "$commit_rc" -eq 0

finish
