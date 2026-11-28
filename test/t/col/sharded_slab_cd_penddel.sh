#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# The writers of ONE partition scale. (1) 16 sessions that insert one row at a time into the single partition of a sift_table and of a sift_col index, with a reader beside them, do at least
# 4 times the work of one session, lose no row to a crash that follows at once, and the table and the index check clean. (2) 16 sessions that update a column no index holds (the per-column
# update pages of the partition) while 2 sessions delete rows of the same partition in blocks that fold the pending deletes do at least 5 times the work of one, none of them waits
# longer than 50 ms for the fold, and the sums are exact. The table and the index are of Format 2.0 on both runs. Writers that each keep a CPU busy cannot do more than the CPUs allow, so
# the factors are at most 0.6 times the cores of the share of the host (CORES, the cores over the lanes of scripts/ci.sh): 2.4 on 4 cores of its own, 0.6 for a lane of 4 that share
# 4 cores, the whole 4 and 5 from 7 and 9 cores up.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 13
SECS=$(knob SIFT_S103_SECS 3 2)
UROWS=20000
DROWS=40000
node_init sc 1 "autovacuum = off
shared_preload_libraries = 'pg_sift'
max_connections = 80${SIFT_TESTING:+
sift.test_create_format1 = off}"
node_start sc || bail "start failed"
D=$(dir sc)
sql sc "CREATE EXTENSION pg_sift" \
	"CREATE TABLE ti (id bigserial, v int) USING sift_table WITH (autovacuum_enabled = false)" \
	"CREATE TABLE hc (id bigserial, v int) WITH (autovacuum_enabled = false)" \
	"CREATE INDEX hc_idx ON hc USING sift_col (id, v)" >/dev/null || bail "setup failed"
echo "INSERT INTO ti (v) VALUES (1);" >"$D/ins_ti.sql"
echo "INSERT INTO hc (v) VALUES (1);" >"$D/ins_hc.sql"
printf '\\set rid random(1, %s)\nUPDATE :tbl SET a = a + 1 WHERE id = :rid;\n' "$UROWS" >"$D/upd.sql"
printf '\\set lo 100001 + random(0, %s)\nDELETE FROM :tbl WHERE id BETWEEN :lo AND :lo + 199;\n' "$((DROWS - 200))" >"$D/del.sql"

tps_of() { awk '/^tps = /{printf "%d", $3}' "$1"; }
txns_of() { awk '/transactions actually processed/{print $NF}' "$1"; }
ratio_ge() { awk -v a="$1" -v b="$2" -v m="$3" 'BEGIN{exit !(b > 0 && a / b >= m)}'; }
scale() { awk -v f="$1" -v c="$CORES" 'BEGIN{m = 0.6 * c; printf "%.1f", f < m ? f : m}'; }
INS_X=$(scale 4.0)
UPD_X=$(scale 5.0)

reader() {
	while [[ ! -e $D/stop ]]; do sql sc "SELECT count(*) FROM $1" >/dev/null 2>>"$D/reader.err" || echo failed >>"$D/reader.err"; done
}

# insert_run SCRIPT CLIENTS TABLE: pgbench, a reader on the table beside it; the TPS and the rows it committed
insert_run() {
	rm -f "$D/stop"
	reader "$3" & rp=$!
	pgbench_bg sc "$2" "$SECS" -f "$D/$1"
	wait "$PGBENCH_PID"
	touch "$D/stop"
	wait "$rp"
	cp "$D/pgbench.log" "$D/run_$1_$2.log"
	TPS=$(tps_of "$D/pgbench.log")
	TXNS=$(txns_of "$D/pgbench.log")
}

: >"$D/reader.err"
insert_run ins_ti.sql 1 ti; ti1=$TPS; ti1_rows=$TXNS
insert_run ins_ti.sql 16 ti; ti16=$TPS; ti_rows=$((ti1_rows + TXNS))
diag "sift_table single-row INSERT: 1 writer $ti1 tps, 16 writers $ti16 tps"
check "sift_table: 16 writers of one partition do >= ${INS_X}x the work of 1 ($ti16 vs $ti1 tps)" ratio_ge "$ti16" "$ti1" "$INS_X"
insert_run ins_hc.sql 1 hc; hc1=$TPS; hc1_rows=$TXNS
insert_run ins_hc.sql 16 hc; hc16=$TPS; hc_rows=$((hc1_rows + TXNS))
diag "sift_col single-row INSERT: 1 writer $hc1 tps, 16 writers $hc16 tps"
check "sift_col: 16 writers of one partition do >= ${INS_X}x the work of 1 ($hc16 vs $hc1 tps)" ratio_ge "$hc16" "$hc1" "$INS_X"
check "the readers met no error" test ! -s "$D/reader.err"

crash sc
node_start sc || bail "restart after the crash failed"
check "sift_table: after the crash every committed row is there ($ti_rows)" test "$(sql sc "SELECT count(*) FROM ti")" == "$ti_rows"
check "sift_col: after the crash every committed row is there ($hc_rows)" test "$(sql sc "SELECT count(*) FROM hc")" == "$hc_rows"
check "sift.check finds nothing in the table and the index" test "$(sql sc "SELECT count(*) FROM sift.check('ti'::regclass)" "SELECT count(*) FROM sift.check('hc_idx'::regclass, true)" | tr '\n' ' ')" == "0 0 "
check "the column scan counts what the heap does" test "$(sql sc "SET sift.enable_agg = on" "SELECT count(*), sum(v) FROM hc" | tail -1)" == "$hc_rows|$hc_rows"

update_run() {
	local tbl=cd$1 dp oid
	sql sc "CREATE TABLE $tbl (id bigint, a bigint, b text, c text, d text, e text) USING sift_table WITH (autovacuum_enabled = false)" \
		"INSERT INTO $tbl SELECT g, 0, repeat('b', 40), repeat('c', 40), repeat('d', 40), repeat('e', 40) FROM generate_series(1, $UROWS) g" \
		"INSERT INTO $tbl SELECT 100000 + g, g, repeat('b', 40), repeat('c', 40), repeat('d', 40), repeat('e', 40) FROM generate_series(1, $DROWS) g" \
		"VACUUM $tbl" >/dev/null || bail "setup of $tbl failed"
	oid=$(sql sc "SELECT '$tbl'::regclass::oid") || bail "cannot read OID of $tbl"
	pgbench -n -h "$D/sock" -p "$(port sc)" -U postgres -c 2 -j 2 -T "$SECS" -D "tbl=$tbl" -f "$D/del.sql" postgres >"$D/del_$1.log" 2>&1 &
	dp=$!
	PGOPTIONS='-c log_lock_waits=on -c deadlock_timeout=50ms' pgbench_bg sc "$1" "$SECS" -D "tbl=$tbl" -f "$D/upd.sql"
	wait "$PGBENCH_PID"
	wait "$dp"
	cp "$D/pgbench.log" "$D/upd_$1.log"
	TPS=$(tps_of "$D/pgbench.log")
	TXNS=$(txns_of "$D/pgbench.log")
	STALLS=$(awk -v oid="$oid" '$0 ~ " (still waiting for|acquired) [[:alpha:]]+Lock on page [0-9]+ of relation " oid " of database " && $(NF - 1) > 50 {n++}
		END {print n + 0}' "$D/postgres.log")
}
update_run 1; up1=$TPS; up1_txns=$TXNS
update_run 16; up16=$TPS; up16_txns=$TXNS
diag "col_delta UPDATE beside 2 block deleters: 1 writer $up1 tps, 16 writers $up16 tps, $STALLS page-lock reports over 50 ms"
check "16 updaters do >= ${UPD_X}x the work of 1 ($up16 vs $up1 tps)" ratio_ge "$up16" "$up1" "$UPD_X"
check "none of the 16 updaters waited more than 50 ms on a page lock ($STALLS reports)" test "$STALLS" -eq 0
errors=$(grep -ac -E '^(pgbench: error|ERROR)|failed transactions: [1-9]' "$D"/{upd,del}_{1,16}.log |
	awk -F: '{n += $NF} END {print n + 0}')
check "the updates and the deletes ended without error" test "$errors" -eq 0
deleted=$(sql sc "SELECT (SELECT count(*) FROM cd1 WHERE id > 100000) < $DROWS
	AND (SELECT count(*) FROM cd16 WHERE id > 100000) < $DROWS")
check "the deleters removed rows in both rounds" test "$deleted" == t
sums=$(sql sc "SELECT sum(a) FROM cd1 WHERE id <= $UROWS" "SELECT sum(a) FROM cd16 WHERE id <= $UROWS" | paste -sd ' ')
check "the sums of the updated columns are exact" test "$sums" == "$up1_txns $up16_txns"
findings=$(sql sc "SELECT (SELECT count(*) FROM sift.check('cd1')) + (SELECT count(*) FROM sift.check('cd16'))")
check "sift.check finds nothing in the updated tables" test "$findings" == 0
finish
