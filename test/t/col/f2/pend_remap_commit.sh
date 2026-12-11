#!/usr/bin/env bash
# A prepared transaction updated a row of a published part (a column delta remap moves it to its new address) and deleted it: its delete is in the pending buffer. A fold of the
# buffer reads the index while that deleter runs, so it does not see the remap: when the deleter commits before the fold decides what waits, the delete still waits for the next fold
# instead of being dropped as the delete of a row compacted away, and the row does not come back.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 3
node_init rc 1 "autovacuum = off
sift.async_maintenance = off
max_prepared_transactions = 2"
node_start rc || bail "start failed"
D=$(dir rc)
said() { wait_for "grep -q '^$2\$' $D/$1.out" 30 || bail "the session $1 did not reach $2"; }
GATE=7301
sql rc "CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE" \
	"CREATE TABLE e (id int8, grp int, v int8)" \
	"INSERT INTO e SELECT g, g % 64, g FROM generate_series(1, 8192) g" \
	"CREATE INDEX e_ix ON e USING sift_col (id, grp, v)" >/dev/null || bail "setup failed"

sess_open rc gate
sess_say gate "SELECT pg_advisory_lock($GATE); \\echo held"
said gate held
sql rc "BEGIN" "UPDATE e SET v = v + 1 WHERE id = 100" "DELETE FROM e WHERE id = 100" "PREPARE TRANSACTION 'rc'" >/dev/null || bail "the prepare failed"
out=$(sql rc "SELECT sift._test_f2_pending('e_ix', 1, NULL)")
[[ $out == 'recs=1 pages=1' ]] || bail "the delete is not pending: $out"
sess_open rc b
sess_say b "SET sift.test_col_del_fold_gate = $GATE; SELECT sift.maintain('e_ix'); \\echo folded"
wait_for "[[ \$(sql rc \"SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted AND objid = $GATE\") == 1 ]]" 30 || bail "the fold did not stop at its gate"
sql rc "COMMIT PREPARED 'rc'" >/dev/null || bail "the commit failed"
sess_say gate "SELECT pg_advisory_unlock($GATE); \\echo released"
said b folded
sql rc "SELECT sift.maintain('e_ix')" >/dev/null || bail "the second fold failed"
out=$(sql rc "SET sift.enable_agg = on" "SELECT count(*) FROM e WHERE id >= 0")
check "the index does not bring back the row whose deleter committed during the fold" test "$out" == 8191
out=$(sql rc "SET sift.enable_agg = on" "SELECT count(*) FROM e WHERE id = 100")
check "nor finds it by its key" test "$out" == 0
out=$(sql rc "SELECT count(*) FROM sift.check('e_ix', true)")
check "the index verifies" test "$out" == 0
finish
