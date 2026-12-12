#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# Concurrent column-delta flush at cap - 1: three writers all plan column deltas when the chain has cap - 1 pages; W1 and W2 hold SIFT_F2_GATE_COL_DELTA_RUN while W3 commits page cap,
# then W1 and W2 resume (one fills page cap in place, the other needs a new page and must re-check under the partition change lock and fall back cleanly to regular delete+reinsert).
. "${SIFT_REPO:?}/test/t/lib/common.bash"

G=7800
plan 7
node_init cc 103 "autovacuum = off
sift.maintenance_naptime = 60000
sift.async_maintenance = off
sift.test_create_format1 = off
sift.test_limits = 'col_delta_max_pages=4'"
node_start cc || bail "start failed"
D=$(dir cc)
sql cc "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" "CREATE EXTENSION pageinspect" \
	"CREATE TABLE items (id int PRIMARY KEY, k int, v1 int, v2 text, v3 text, v4 text) USING sift_table WITH (autovacuum_enabled = false)" \
	"CREATE TABLE items_h (LIKE items INCLUDING ALL) USING heap" \
	"CREATE INDEX items_k ON items (k)" \
	"INSERT INTO items SELECT g, g % 50, g, 'a' || g, 'b' || g, 'c' || g FROM generate_series(1, 2000) g" \
	"INSERT INTO items_h SELECT * FROM items" \
	"SELECT sift.maintain('items')" >/dev/null || bail "setup failed"

# Grow the col_delta chain to cap - 1 = 3 full pages (2 * ~3600B rows per page).
for p in 1 2 3; do
	sql cc "BEGIN" \
		"UPDATE items SET v2 = repeat('p' || $p || '_', 900) || id WHERE id = $((p * 10))" \
		"UPDATE items SET v2 = repeat('q' || $p || '_', 900) || id WHERE id = $((p * 10 + 1))" \
		"COMMIT" \
		"UPDATE items_h SET v2 = repeat('p' || $p || '_', 900) || id WHERE id = $((p * 10))" \
		"UPDATE items_h SET v2 = repeat('q' || $p || '_', 900) || id WHERE id = $((p * 10 + 1))" >/dev/null
done
pages() {
	sql cc "SELECT count(*)::int FROM generate_series(0, pg_relation_size('items') / 8192 - 1) n
		WHERE get_byte(get_raw_page('items', n::int), 8176) + 256 * get_byte(get_raw_page('items', n::int), 8177) = 42"
}
waiting() { sql cc "SELECT count(*) FROM pg_stat_activity WHERE application_name = 'cap_writer' AND wait_event_type = 'Lock' AND wait_event = 'advisory'"; }
check "chain starts at cap - 1 (3 pages)" test "$(pages)" == 3

rm -f "$D/H.in"; mkfifo "$D/H.in"
psql -X -At -q -h "$D/sock" -p "$(port cc)" -U postgres -d postgres <"$D/H.in" >"$D/H.out" 2>&1 &
exec {H}>"$D/H.in"
echo "SELECT pg_advisory_lock($((G + $(phase SIFT_F2_GATE_COL_DELTA_RUN))));" >&"$H"
echo '\echo @@held' >&"$H"
wait_for "grep -q '@@held' '$D/H.out'" 30 || bail "the gate was not taken"

# W1 and W2 both enter at chain_pages = 3 (cap - 1), each staging a ~3600-byte patch, and pause at SIFT_F2_GATE_COL_DELTA_RUN (16).
sql cc "SET application_name = 'cap_writer'" "SET sift.test_phase_gate = $G" \
	"UPDATE items SET v1 = v1 + 100, v2 = repeat('w1_', 900) || id WHERE id = 201" >"$D/w1.out" 2>&1 &
W1=$!
sql cc "SET application_name = 'cap_writer'" "SET sift.test_phase_gate = $G" \
	"UPDATE items SET v1 = v1 + 100, v2 = repeat('w2_', 900) || id WHERE id = 202" >"$D/w2.out" 2>&1 &
W2=$!
check "writers 1 and 2 wait with their batches encoded" wait_for "[[ \$(waiting) == 2 ]]" 60

# W3 pushes the chain to cap = 4 pages.
sql cc "UPDATE items SET v2 = repeat('w3_', 900) || id WHERE id = 301" \
	"UPDATE items_h SET v2 = repeat('w3_', 900) || id WHERE id = 301" >/dev/null
check "chain reached cap (4 pages)" test "$(pages)" == 4

echo "SELECT pg_advisory_unlock($((G + $(phase SIFT_F2_GATE_COL_DELTA_RUN))));" >&"$H"
wait "$W1" || bail "writer 1 failed: $(cat "$D/w1.out")"
wait "$W2" || bail "writer 2 failed: $(cat "$D/w2.out")"
exec {H}>&-
wait
sql cc "UPDATE items_h SET v1 = v1 + 100, v2 = repeat('w1_', 900) || id WHERE id = 201" \
	"UPDATE items_h SET v1 = v1 + 100, v2 = repeat('w2_', 900) || id WHERE id = 202" >/dev/null

check "chain never exceeded cap" test "$(pages)" -le 4
same=$(sql cc "SELECT NOT EXISTS (SELECT * FROM items EXCEPT SELECT * FROM items_h) AND NOT EXISTS (SELECT * FROM items_h EXCEPT SELECT * FROM items)")
check "all rows match heap twin after fallback" test "$same" == t
idx_match=$(sql cc "SET enable_seqscan = off; SELECT count(*)::int FROM items WHERE k IN (1, 2) AND v1 > 100")
idx_want=$(sql cc "SELECT count(*)::int FROM items_h WHERE k IN (1, 2) AND v1 > 100")
check "secondary index finds fallback-updated rows ($idx_match == $idx_want)" test "$idx_match" == "$idx_want"
check "sift.check is clean" test "$(sql cc "SELECT count(*) FROM sift.check('items'::regclass, true)")" == 0
finish
