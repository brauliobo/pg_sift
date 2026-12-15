#!/usr/bin/env bash
# The L1 summary of the partition entries (SIFT_COMPAT_PART_L1_COUNT): an index the library before it wrote (SIFT_L1_BASE_REF, default the last 6.0 commit without it) stays
# readable by that library after the writes of this tree that keep its part lists (rows into the slab, deletes), as no leaf it writes holds a summary; the first commit that
# writes one sets the bit, and the older library then refuses the index with the format error.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
REPO=${SIFT_REPO:?}
if ((PG_MAJOR != 18)); then echo '1..0 # SKIP the older libraries build on PostgreSQL 18 only (two library roots)'; exit 0; fi
newroot=$ROOT
build_old "${SIFT_L1_BASE_REF:-b3f9c58e77}"; oldroot=$OLDROOT

plan 6
node_init base 21 "autovacuum = off
sift.async_maintenance = off"
on_root() { node_stop base; use_root base "$1"; node_start base || bail "the server does not start on $1"; }
summary_bit() {
	sql base "CREATE FUNCTION pg_temp.meta_compat(regclass) RETURNS int8 AS 'pg_sift', 'sift_test_meta_compat_flags' LANGUAGE C STRICT" \
		"SELECT pg_temp.meta_compat('events_col') & (1 << 21) <> 0"
}
scan='SELECT count(*), sum(v) FROM events WHERE id >= 1'
same_as_heap() {
	local index heap
	index=$(sql base 'SET enable_seqscan = off' 'SET enable_indexscan = off' 'SET sift.enable_agg = off' "$scan" 2>&1)
	heap=$(sql base 'SET enable_bitmapscan = off' 'SET enable_indexscan = off' 'SET sift.enable_agg = off' "$scan")
	[[ $index == "$heap" ]] || { diag "index: $index / heap: $heap"; return 1; }
}

on_root "$oldroot"
sql base 'CREATE EXTENSION pg_sift' 'CREATE TABLE events (id int NOT NULL, v int NOT NULL)' \
	'INSERT INTO events SELECT i, i % 17 FROM generate_series(1, 2048) g(i)' \
	"CREATE INDEX events_col ON events USING sift_col (id, v) WITH (key_order = 'id')" >/dev/null || bail "the older library did not write the index"

on_root "$newroot"
check "the older library wrote no L1 summary" test "$(summary_bit)" = f
sql base 'INSERT INTO events SELECT i, i % 17 FROM generate_series(2049, 2112) g(i)' 'DELETE FROM events WHERE id % 97 = 0' >/dev/null || bail "the writes of this tree failed"
check "rows into the slab and deletes leave the bit clear" test "$(summary_bit)" = f

on_root "$oldroot"
check "the older library reads the index after those writes as the heap" same_as_heap

on_root "$newroot"
sql base 'VACUUM events' >/dev/null || bail "VACUUM failed"
check "the VACUUM that writes the parts sets the bit" test "$(summary_bit)" = t
check "this tree reads the index as the heap" same_as_heap

on_root "$oldroot"
refused=$(sql base 'SET enable_seqscan = off' 'SET enable_indexscan = off' "$scan" 2>&1)
check "the older library refuses the index with the format error (${refused//$'\n'/ })" grep -qE 'needs features this pg_sift does not have|uses on-disk format 2\.[34], but this pg_sift reads up to' <<<"$refused"
node_stop base
finish
