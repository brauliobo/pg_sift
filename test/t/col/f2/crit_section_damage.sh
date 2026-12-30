#!/usr/bin/env bash
# A page of pending deletes whose length was damaged, with a right checksum, refuses the next delete: the statement fails, and the server and its other sessions go on.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 4
node_init primary 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off"
node_start primary || bail "start failed"
sql primary "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" "CREATE EXTENSION pageinspect" "CREATE TABLE events (id int PRIMARY KEY, quantity int)" \
	"CREATE INDEX events_idx ON events USING sift_col (id, quantity) WITH (track_changes = 'id')" >/dev/null || bail "setup failed"
delete_row() { sql primary "SELECT sift._test_f2_delete('events_idx', 1, NULL, 9000, $1, 1, 1, 0)" 2>&1; }
delete_row 1 >/dev/null || bail "the first delete failed"
BLOCK=$(sql primary "SELECT first_block FROM sift.col_extents('events_idx') WHERE what = 'pend_del' LIMIT 1")
[[ -n $BLOCK ]] || bail "no page of pending deletes"

# Prints the length and the checksum of the page, and those of the page with 8 bytes more.
sums() {
	sql primary "SELECT encode(get_raw_page('events_idx', $BLOCK), 'hex')" | python3 -I -c '
import struct, sys
page = bytes.fromhex(sys.stdin.read().strip())
def sum_to(end):
    crc = 0xFFFFFFFF
    for byte in page[36:end]:
        crc ^= byte
        for _ in range(8):
            crc = crc >> 1 ^ (0x82F63B78 if crc & 1 else 0)
    return crc ^ 0xFFFFFFFF
lower, stored = struct.unpack_from("<H", page, 12)[0], struct.unpack_from("<I", page, 32)[0]
print(int(stored == sum_to(lower)), lower + 8, sum_to(lower + 8))'
}
read -r known lower sum <<<"$(sums)"
check "the test computes the checksum of the page as the server does" test "$known" == 1
STARTED=$(sql primary "SELECT pg_postmaster_start_time()")
sql primary "SELECT sift._test_poke('events_idx', $BLOCK, 12, $lower, 2), sift._test_poke('events_idx', $BLOCK, 32, $sum, 4)" >/dev/null || bail "damage failed"
out=$(delete_row 2)
check "the delete fails with an error of the page" grep -q "ERROR:.*pending deletes" <<<"$out"
check "no critical section ended the server" bash -c '! grep -q "PANIC" "$1"' _ "$(dir primary)/postgres.log"
check "the server is still the one that was started" test "$(sql primary "SELECT pg_postmaster_start_time()")" == "$STARTED"
finish
