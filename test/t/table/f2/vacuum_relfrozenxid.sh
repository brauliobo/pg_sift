#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# relfrozenxid of a sift_table never passes a row version that is not frozen:
#   1 a VACUUM after a writer that stores frozen rows and a few normal ones beside them
#   2 a VACUUM (FREEZE) that ends after it published an interim value, whatever ends it
#   3 a write buffer page whose stored minimum hides a normal writer, as older versions wrote it
#   4 a part whose deletes are not settled yet
#   5 settled deletes that share a part with a later delete
#   6 sift.check reports a table whose relfrozenxid already passed a row version, and a plain VACUUM repairs it
. "${SIFT_REPO:?}/test/t/lib/common.bash"
. "${SIFT_REPO:?}/test/t/lib/conc.bash"

plan 38
node_init rf 0 "$WAL_CONF
autovacuum = off
sift.async_maintenance = off
max_prepared_transactions = 4"
node_start rf || bail "start failed"
sql rf "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "setup failed"
D=$(dir rf)

at_risk() {
	sql rf "SELECT count(*) FROM $1 WHERE xmin::text::bigint >= 3 AND age(xmin) > (SELECT age(relfrozenxid) FROM pg_class WHERE oid = '$1'::regclass)"
}
burn() { sql rf "DO \$\$ BEGIN FOR i IN 1..20 LOOP PERFORM pg_current_xact_id(); COMMIT; END LOOP; END \$\$"; }
safe() { out=$(at_risk "$2"); check "$1" test "$out" == 0; }
make() { sql rf "CREATE TABLE $1 (id bigint, pad text) USING sift_table WITH (autovacuum_enabled = false)"; }
rows() { echo "SELECT g, md5(g::text) FROM generate_series($1, $2) g"; }

frozen_copy_freeze() { sql rf "BEGIN" "TRUNCATE $1" "COPY $1 (id) FROM PROGRAM 'seq 50' (FREEZE)" "COMMIT"; }
frozen_vacuum_freeze() { sql rf "INSERT INTO $1 $(rows 1 50)" "VACUUM (FREEZE) $1"; }
frozen_vacuum_full() { sql rf "INSERT INTO $1 $(rows 1 9000)" "VACUUM (FULL, FREEZE) $1"; }
frozen_bulk_load() { sql rf "INSERT INTO $1 $(rows 1 20000)" "VACUUM (FREEZE) $1" "INSERT INTO $1 $(rows 20001 29000)"; }
frozen_build() { sql rf "INSERT INTO $1 $(rows 1 9000)" "VACUUM (FREEZE) $1" "CREATE INDEX ON $1 (id)"; }
then_inserts() { sql rf "INSERT INTO $1 $(rows 100001 100021)"; }
then_changes() { sql rf "INSERT INTO $1 $(rows 100001 100021)" "UPDATE $1 SET pad = 'u' WHERE id = 3" "DELETE FROM $1 WHERE id = 4"; }
for writer in copy_freeze vacuum_freeze vacuum_full bulk_load build; do
	for writes in inserts changes; do
		t=${writer}_$writes
		make "$t" && "frozen_$writer" "$t" >/dev/null && "then_$writes" "$t" >/dev/null || bail "$t failed"
		burn
		for pass in first second; do
			sql rf "VACUUM $t" >/dev/null || bail "vacuum $t failed"
			safe "$writer, then small $writes: the $pass VACUUM keeps relfrozenxid behind them" "$t"
		done
	done
done
sql rf "CREATE MATERIALIZED VIEW mv USING sift_table AS $(rows 1 50)" "REFRESH MATERIALIZED VIEW mv" >/dev/null || bail "mv failed"
burn
sql rf "VACUUM mv" >/dev/null
safe "REFRESH MATERIALIZED VIEW: VACUUM keeps relfrozenxid behind its rows" mv

PAD="md5(g::text) || md5((g * 7 + k)::text) || md5((g * 11 + k)::text)"
fill() { sql rf "INSERT INTO $1 SELECT k, $4 + g, $PAD FROM generate_series($2, $3) k, generate_series(1, $5) g" >/dev/null || bail "fill $1 failed"; }
partitioned() {
	local t=$1
	sql rf "CREATE TABLE $t (k int, id bigint, pad text, PRIMARY KEY (k, id)) USING sift_table WITH (autovacuum_enabled = false)" \
		"SELECT sift._test_f2_split_many('$t', 1, NULL, 89, 1)" >/dev/null || bail "split $t failed"
	fill "$t" 81 88 0 8192
	sql rf "BEGIN" "SELECT pg_current_xact_id()" "PREPARE TRANSACTION 'hold_$t'" >/dev/null || bail "hold $t failed"
	fill "$t" 81 88 100000 8192
	sql rf "SELECT status FROM sift.maintain('$t')" "ROLLBACK PREPARED 'hold_$t'" >/dev/null || bail "maintain $t failed"
	for k in 1 21 41 61; do fill "$t" $k $((k + 19)) 0 200; done
	burn
}
GATE=88200
PHASE=$((GATE + $(phase SIFT_F2_GATE_VACUUM_INTERIM)))
end_cancel() { sql rf "SELECT pg_cancel_backend(pid) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted AND objid = $PHASE"; }
end_terminate() { sql rf "SELECT pg_terminate_backend(pid) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted AND objid = $PHASE"; }
end_error() { :; }
for end in cancel terminate error; do
	t=ends_$end
	partitioned "$t"
	tap_tx_hold rf "gate_$end" "SELECT pg_advisory_lock($PHASE)"
	wait_ms=0; [[ $end != error ]] || wait_ms=200
	before=$(sql rf "SELECT relfrozenxid FROM pg_class WHERE oid = '$t'::regclass")
	sql rf "SET sift.test_phase_gate = $GATE" "SET lock_timeout = $wait_ms" "VACUUM (FREEZE) $t" >"$D/$t.out" 2>&1 &
	vacuum=$!
	[[ $end == error ]] || tap_tx_wait_blocked rf 1 advisory "$PHASE" || bail "VACUUM did not publish an interim value: $(cat "$D/$t.out")"
	"end_$end" >/dev/null
	wait "$vacuum" && bail "VACUUM of $t was not cut short"
	tap_tx_release "gate_$end"
	out=$(sql rf "SELECT age(relfrozenxid) < age('$before'::xid) FROM pg_class WHERE oid = '$t'::regclass")
	check "$end: the interim value was published" test "$out" == t
	safe "$end: an interim relfrozenxid is behind every partition VACUUM did not reach" "$t"
done
days() {
	local d
	for ((d = $2; d <= $3; d++)); do
		sql rf "INSERT INTO $1 SELECT $4 + g, timestamptz '2025-01-01 00:00+00' + $d * interval '1 day' + (g + $5) * interval '1 second', md5(g::text) || md5((g * 7)::text) || md5((g * 11 + $4)::text)
			FROM generate_series(1, 8192) g" >/dev/null || bail "days of $1 failed"
	done
}
sql rf "CREATE TABLE ends_limit (id bigint, ts timestamptz, pad text) USING sift_table WITH (autovacuum_enabled = false)" "SELECT sift.table_set_option('ends_limit', 'time_slice', '1 day')" >/dev/null || bail "ends_limit failed"
days ends_limit 7 7 5000000 0
sql rf "VACUUM (FREEZE) ends_limit" >/dev/null || bail "freeze ends_limit failed"
days ends_limit 0 6 0 0
sql rf "BEGIN" "SELECT pg_current_xact_id()" "PREPARE TRANSACTION 'hold_ends_limit'" >/dev/null || bail "hold ends_limit failed"
days ends_limit 0 6 1000000 40000
sql rf "SELECT status FROM sift.maintain('ends_limit')" "ROLLBACK PREPARED 'hold_ends_limit'" >/dev/null || bail "maintain ends_limit failed"
burn
sql rf "INSERT INTO ends_limit VALUES (9000000, '2025-01-08 02:00+00', 'x')" >/dev/null || bail "ends_limit: last row failed"
sql rf "ALTER TABLE ends_limit SET (autovacuum_enabled = true, autovacuum_vacuum_insert_threshold = 0, autovacuum_vacuum_insert_scale_factor = 0)" \
	"ALTER SYSTEM SET sift.vacuum_rewrite_limit = 1" "ALTER SYSTEM SET autovacuum_naptime = 1" "ALTER SYSTEM SET autovacuum = on" "SELECT pg_reload_conf()" >/dev/null || bail "autovacuum failed"
autovacuumed() { [[ $(sql rf "SELECT autovacuum_count > 0 FROM pg_stat_all_tables WHERE relid = 'ends_limit'::regclass") == t ]]; }
wait_for autovacuumed 60 || bail "no autovacuum of ends_limit"
sql rf "ALTER SYSTEM SET autovacuum = off" "SELECT pg_reload_conf()" "ALTER TABLE ends_limit SET (autovacuum_enabled = false)" >/dev/null || bail "autovacuum stays on"
safe "an autovacuum that stops at its rewrite limit keeps relfrozenxid behind what it left" ends_limit

make old_page && frozen_copy_freeze old_page >/dev/null && sql rf "INSERT INTO old_page $(rows 100001 100021)" >/dev/null || bail "old_page failed"
burn
file=$(sql rf "SELECT pg_relation_filepath('old_page')")
sql rf "CHECKPOINT" >/dev/null
node_stop rf
pg_checksums --disable -D "$D/data" >/dev/null 2>&1
python3 - "$D/data/$file" <<'P' || bail "no open write buffer page to damage"
import struct, sys
def crc32c(data):
    crc = 0xFFFFFFFF
    for byte in data:
        crc ^= byte
        for _ in range(8):
            crc = crc >> 1 ^ (0x82F63B78 if crc & 1 else 0)
    return crc ^ 0xFFFFFFFF
SLAB, FROZEN, pages = 0x4C305342, 2, 0
with open(sys.argv[1], "r+b") as f:
    data = f.read()
    for at in range(0, len(data), 8192):
        page = bytearray(data[at:at + 8192])
        magic, flags = struct.unpack_from("<IH", page, 24)
        if magic == SLAB and flags & 0b11 == 0:
            struct.pack_into("<Q", page, 48, FROZEN)
            struct.pack_into("<I", page, 32, crc32c(page[36:struct.unpack_from("<H", page, 12)[0]]))
            f.seek(at)
            f.write(page)
            pages += 1
sys.exit(pages == 0)
P
node_start rf || bail "restart failed"
first=$(sql rf "VACUUM old_page" 2>&1) && next=$(sql rf "VACUUM old_page" 2>&1) || bail "vacuum old_page failed"
safe "a page whose stored minimum hides a normal writer holds relfrozenxid back" old_page
check "VACUUM settles such a page in one pass and says nothing about it afterwards" test "$(grep -c 'does not tell' <<<"$next")" == 0
out=$(sql rf "SELECT count(*) FROM sift.check('old_page', true)")
check "and sift.check accepts the table" test "$out" == 0

make deleted && sql rf "INSERT INTO deleted $(rows 1 20000)" "VACUUM (FREEZE) deleted" >/dev/null || bail "deleted failed"
burn
sql rf "BEGIN" "SELECT pg_current_xact_id()" "PREPARE TRANSACTION 'hold_deleted'" "DELETE FROM deleted WHERE id % 7 = 0" >/dev/null || bail "delete failed"
burn
held=$(sql rf "SELECT transaction FROM pg_prepared_xacts WHERE gid = 'hold_deleted'")
sql rf "VACUUM deleted" >/dev/null || bail "vacuum deleted failed"
out=$(sql rf "SELECT relfrozenxid FROM pg_class WHERE oid = 'deleted'::regclass")
check "a part with deletes that are not settled lets relfrozenxid advance to the oldest open transaction ($held)" test "$out" == "$held"
sql rf "ROLLBACK PREPARED 'hold_deleted'" "VACUUM deleted" >/dev/null || bail "settle deleted failed"
out=$(sql rf "SELECT (SELECT count(*) FROM deleted) || ' ' || (SELECT count(*) FROM sift.check('deleted', true))")
check "and the deletes stay" test "$out" == "17143 0"

make shared && sql rf "INSERT INTO shared $(rows 1 20000)" "VACUUM (FREEZE) shared" "DELETE FROM shared WHERE id % 1000 = 0" >/dev/null || bail "shared failed"
deleter=$(sql rf "SELECT pg_current_xact_id()")
burn
sql rf "SELECT status FROM sift.maintain('shared')" "VACUUM shared" >/dev/null || bail "vacuum shared failed"
out=$(sql rf "SELECT age(relfrozenxid) < age('$deleter'::xid) FROM pg_class WHERE oid = 'shared'::regclass")
check "VACUUM clears the ids of settled deletes, so relfrozenxid passes them" test "$out" == t
sql rf "BEGIN" "SELECT pg_current_xact_id()" "PREPARE TRANSACTION 'hold_shared'" "DELETE FROM shared WHERE id BETWEEN 9001 AND 9600" "SELECT status FROM sift.maintain('shared')" >/dev/null || bail "second delete failed"
out=$(sql rf "SELECT (SELECT count(*) FROM shared) || ' ' || (SELECT count(*) FROM sift.check('shared', true))")
check "and a later delete in the same part does not bring them back" test "$out" == "19380 0"
sql rf "ROLLBACK PREPARED 'hold_shared'" >/dev/null || bail "release shared failed"

make passed && sql rf "INSERT INTO passed $(rows 1 9000)" "INSERT INTO passed $(rows 9001 9021)" >/dev/null || bail "passed failed"
burn
sql rf "UPDATE pg_class SET relfrozenxid = pg_current_xact_id()::xid WHERE oid = 'passed'::regclass" >/dev/null || bail "pg_class failed"
out=$(sql rf "SELECT * FROM sift.check('passed')" 2>&1)
check "sift.check reports a relfrozenxid that passed a row version" grep -q "relfrozenxid of the table" <<<"$out"
sql rf "VACUUM passed" >/dev/null || bail "vacuum passed failed"
safe "a plain VACUUM repairs it" passed
out=$(sql rf "SELECT (SELECT count(*) FROM passed) || ' ' || (SELECT count(*) FROM sift.check('passed'))")
check "and sift.check has nothing left to report" test "$out" == "9021 0"
finish
