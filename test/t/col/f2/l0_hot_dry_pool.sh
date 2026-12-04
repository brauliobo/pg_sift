#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# A hot partition whose shard tails fill while the pool of metadata pages is dry: with no lease table (sift.test_dsm_fail = sift_shm_lease, as with a full /dev/shm) the apply of a shard
# under its stripe never gets a page from the pool, and every writer takes its spare pages outside the stripe and submits again. 16 sessions that insert one row at a time into the single
# partition of a sift_col index and of a sift_table make it hot and rotate its shard tails; each run ends within its time (a writer that went back to the lock of the partition and found
# the directory again would spin there forever, and the statement timeout ends it), with every committed row there and nothing for the check to find.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 7
SECS=$(knob SIFT_S107_SECS 3 2)
node_init dp 1 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.test_create_format1 = off
sift.test_dsm_fail = 'sift_shm_lease'
statement_timeout = '60s'
max_connections = 40"
node_start dp || bail "start failed"
D=$(dir dp)
sql dp "CREATE EXTENSION pg_sift" \
	"CREATE FUNCTION l0_hot_dirs(regclass) RETURNS int4 LANGUAGE C STRICT AS 'pg_sift', 'sift_test_f2_l0_hot_dirs'" \
	"CREATE TABLE ti (id bigserial, v int) USING sift_table WITH (autovacuum_enabled = false)" \
	"CREATE TABLE hc (id bigserial, v int) WITH (autovacuum_enabled = false)" \
	"CREATE INDEX hc_idx ON hc USING sift_col (id, v)" >/dev/null || bail "setup failed"

# hot_run TABLE REL: 16 writers of single-row INSERTs into TABLE; HOT the most partitions of REL that were hot at one look, ROWS the rows they committed, FAILED the errors pgbench saw
hot_run() {
	echo "INSERT INTO $1 (v) VALUES (1);" >"$D/ins_$1.sql"
	pgbench_bg dp 16 "$SECS" -f "$D/ins_$1.sql"
	HOT=0
	while kill -0 "$PGBENCH_PID" 2>/dev/null; do
		h=$(sql dp "SELECT l0_hot_dirs('$2')")
		((h > HOT)) && HOT=$h
	done
	wait "$PGBENCH_PID"
	ROWS=$(awk '/transactions actually processed/{print $NF}' "$D/pgbench.log")
	FAILED=$(grep -c 'ERROR' "$D/pgbench.log" || true)
}

hot_run hc hc_idx
diag "sift_col: $ROWS rows, $HOT hot partitions, $FAILED errors"
check "sift_col: 16 writers of one partition make it hot with no pool ($HOT)" test "$HOT" -ge 1
check "sift_col: no writer spins until the statement timeout ($FAILED errors)" test "$FAILED" == 0
check "sift_col: every committed row is there ($ROWS)" test "$(sql dp "SELECT count(*) FROM hc")" == "$ROWS"
hot_run ti ti
diag "sift_table: $ROWS rows, $HOT hot partitions, $FAILED errors"
check "sift_table: 16 writers of one partition make it hot with no pool ($HOT)" test "$HOT" -ge 1
check "sift_table: no writer spins until the statement timeout ($FAILED errors)" test "$FAILED" == 0
check "sift_table: every committed row is there ($ROWS)" test "$(sql dp "SELECT count(*) FROM ti")" == "$ROWS"
check "sift.check finds nothing in the table and the index" test "$(sql dp "SELECT count(*) FROM sift.check('ti'::regclass)" "SELECT count(*) FROM sift.check('hc_idx'::regclass, true)" | tr '\n' ' ')" == "0 0 "
finish
