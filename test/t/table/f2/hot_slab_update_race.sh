#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# An UPDATE of a row in a hot micro-slab directory must not return TM_Deleted when a concurrent flush moves the active directory into a new directory while holding the flush lock.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 5
G=7610
node_init hsu 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off
max_connections = 40"
node_start hsu || bail "start failed"
D=$(dir hsu)
sql hsu "CREATE EXTENSION pg_sift" \
	"CREATE FUNCTION l0_hot_dirs(regclass) RETURNS int4 LANGUAGE C STRICT AS 'pg_sift', 'sift_test_f2_l0_hot_dirs'" \
	"CREATE TABLE m_tbl (id int8, grp int, v int8, pad text, CONSTRAINT m_tbl_pk PRIMARY KEY (id) DEFERRABLE INITIALLY DEFERRED) USING sift_table WITH (autovacuum_enabled = false)" \
	"INSERT INTO m_tbl SELECT g, g % 64, g % 1000, 'wire tail' || g FROM generate_series(1, 8192) g" \
	"ANALYZE m_tbl" "CREATE SEQUENCE hot_seq START 100000" >/dev/null || bail "setup failed"

echo "INSERT INTO m_tbl (id, grp, v, pad) VALUES (nextval('hot_seq'), 1, 1, 'hot');" >"$D/hot.sql"
for _ in 1 2 3 4 5; do
	pgbench_bg hsu 8 1 -f "$D/hot.sql"
	wait "$PGBENCH_PID" || true
	[[ $(sql hsu "SELECT l0_hot_dirs('m_tbl')") -ge 1 ]] && break
done
check "partition promoted to a hot shard directory" test "$(sql hsu "SELECT l0_hot_dirs('m_tbl')")" -ge 1

if [[ $(sql hsu "SELECT count(*) FROM pg_settings WHERE name = 'sift.test_phase_gate'") != 1 ]]; then
	skip 4 "the release library has no test phase gate"
	finish
	exit 0
fi

# Seed enough small transactions into the hot directory so writing its part leaves a window under flush_lock.
echo "INSERT INTO m_tbl SELECT nextval('hot_seq'), g % 64, g, repeat('x', 40) FROM generate_series(1, 10) g;" >"$D/fill.sql"
pgbench -h "$(node_sock hsu)" -p "$(port hsu)" -U postgres -n -c 1 -j 1 -t 50 -f "$D/fill.sql" postgres >/dev/null 2>&1 || bail "fill failed"

sess_open hsu gate
sess_say gate "SELECT pg_advisory_lock($((G + $(phase SIFT_F2_GATE_MANIFEST)))); \echo held"
wait_for "grep -q '^held$' '$D/gate.out'" 30 || bail "gate lock failed"

(sql hsu "SET sift.test_phase_gate = $G" "SELECT sift.promote('m_tbl')" >"$D/prom.out" 2>&1; echo $? >"$D/prom.rc") &
FPID=$!
wait_for "[[ \$(sql hsu \"SELECT count(*) FROM pg_stat_activity WHERE query LIKE '%sift.promote%' AND wait_event_type = 'Lock' AND wait_event = 'advisory'\") == 1 ]]" 30 || bail "flusher did not reach gate"

sess_say gate "SELECT pg_advisory_unlock($((G + $(phase SIFT_F2_GATE_MANIFEST)))); \echo released"
wait_for "grep -q '^released$' '$D/gate.out'" 30 || bail "gate unlock failed"

# Both a key-changing UPDATE (deferrable PK resolution) and a non-key UPDATE on rows in the active directory must succeed.
sql hsu "BEGIN" "INSERT INTO m_tbl (id, grp, v, pad) VALUES (1, 0, 0, 'dup')" "UPDATE m_tbl SET id = 9999999 WHERE id = 1 AND pad = 'dup'" \
	"INSERT INTO m_tbl (id, grp, v, pad) VALUES (9999998, 0, 10, 'nk')" "UPDATE m_tbl SET v = 42 WHERE id = 9999998" "COMMIT" >"$D/upd.out" 2>&1
rc=$?
wait "$FPID" || true
sess_close gate

check "deferred-PK key update and non-key update on active hot directory committed ($rc)" test "$rc" -eq 0
check "updated rows have expected values" test "$(sql hsu "SELECT count(*) FILTER (WHERE id = 1) || '|' || count(*) FILTER (WHERE id = 9999999 AND pad = 'dup') || '|' || count(*) FILTER (WHERE id = 9999998 AND v = 42) FROM m_tbl")" == "1|1|1"
check "sift.check finds no issues" test "$(sql hsu "SELECT count(*) FROM sift.check('m_tbl'::regclass, true)")" == 0
check "deferred-PK table has no duplicate keys" test "$(sql hsu "SELECT count(*) - count(DISTINCT id) FROM m_tbl")" == 0
finish
