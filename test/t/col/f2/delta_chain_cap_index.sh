#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
# The column deltas of a sift_col index at the cap of their chain, raced: two writers plan their deltas when the chain has cap - 1 pages and wait at SIFT_F2_GATE_COL_DELTA_RUN, a third
# fills the chain to the cap, and when the two resume the one that finds no room stages its rows as a tombstone and a new entry each (col/f2/col_delta/fallback.c). The chain never passes
# the cap, the answers through the index are the heap's, and the index verifies against every heap row.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

G=7900
plan 7
node_init ci 104 "autovacuum = off
sift.maintenance_naptime = 60000
sift.async_maintenance = off
sift.test_create_format1 = off
sift.test_limits = 'col_delta_max_pages=4'"
node_start ci || bail "start failed"
D=$(dir ci)
sql ci "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" "CREATE EXTENSION pageinspect" \
	"CREATE TABLE items (id int PRIMARY KEY, k int, v1 int, v2 text) WITH (autovacuum_enabled = false)" \
	"INSERT INTO items SELECT g, g % 50, g, 'a' || g FROM generate_series(1, 2000) g" \
	"CREATE INDEX items_col ON items USING sift_col (id, k, v1, v2)" "VACUUM items" >/dev/null || bail "setup failed"

# the pages of the chain: their type in the special space is the column delta page's
pages() {
	sql ci "SELECT count(*)::int FROM generate_series(0, pg_relation_size('items_col') / 8192 - 1) n
		WHERE get_byte(get_raw_page('items_col', n::int), 8176) + 256 * get_byte(get_raw_page('items_col', n::int), 8177) = 42"
}
waiting() { sql ci "SELECT count(*) FROM pg_stat_activity WHERE application_name = 'cap_writer' AND wait_event_type = 'Lock' AND wait_event = 'advisory'"; }

# the chain grows to cap - 1 = 3 pages (two rows of about 1800 bytes a page)
for p in 1 2 3; do
	sql ci "BEGIN" "UPDATE items SET v2 = repeat('p' || $p || '_', 900) || id WHERE id = $((p * 10))" \
		"UPDATE items SET v2 = repeat('q' || $p || '_', 900) || id WHERE id = $((p * 10 + 1))" "COMMIT" >/dev/null
done
check "the chain starts at cap - 1 (3 pages)" test "$(pages)" == 3

tap_tx_hold ci gate "SELECT pg_advisory_lock($((G + $(phase SIFT_F2_GATE_COL_DELTA_RUN))))"
sql ci "SET application_name = 'cap_writer'" "SET sift.test_phase_gate = $G" \
	"UPDATE items SET v1 = v1 + 100, v2 = repeat('w1_', 900) || id WHERE id = 201" >"$D/w1.out" 2>&1 &
W1=$!
sql ci "SET application_name = 'cap_writer'" "SET sift.test_phase_gate = $G" \
	"UPDATE items SET v1 = v1 + 100, v2 = repeat('w2_', 900) || id WHERE id = 202" >"$D/w2.out" 2>&1 &
W2=$!
check "writers 1 and 2 wait with their deltas encoded" wait_for "[[ \$(waiting) == 2 ]]" 60

sql ci "UPDATE items SET v2 = repeat('w3_', 900) || id WHERE id = 301" >/dev/null
check "the chain reached the cap (4 pages)" test "$(pages)" == 4

tap_tx_release gate
wait "$W1" || bail "writer 1 failed: $(cat "$D/w1.out")"
wait "$W2" || bail "writer 2 failed: $(cat "$D/w2.out")"

check "the chain never passed the cap" test "$(pages)" -le 4
q="SELECT count(*), sum(v1), md5(string_agg(v2, ',' ORDER BY id)) FROM items WHERE k IN (1, 2, 10, 11)"
plain=$(sql ci "SET sift.enable_agg = off" "SET sift.enable_scan = off" "SET enable_indexscan = off" "SET enable_bitmapscan = off" "$q")
through=$(sql ci "SET enable_seqscan = off" "SET seq_page_cost = 10000" "$q")
check "the answers through the index are the heap's" test "$through" == "$plain"
check "the index verifies against every heap row" sql ci "SELECT sift.col_verify('items_col', true)"
check "sift.check is clean" test "$(sql ci "SELECT count(*) FROM sift.check('items_col'::regclass, true)")" == 0
finish
