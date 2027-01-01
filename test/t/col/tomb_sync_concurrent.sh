# VACUUM syncs the Format 1 tombstone log from a header count it sampled, then walks the pages. Concurrent
# updates and deletes can publish more entries on those pages after that sample. The walk must stop at the
# sampled count and leave the rest for the next sync. Every committed delete must stay gone.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 5
SECS=$(knob SIFT_TOMB_SYNC_SECS 12 4)
ROWS=$(knob SIFT_TOMB_SYNC_ROWS 20000 4000)
node_init ts 41 "sift.test_create_format1 = on
autovacuum = off"
node_start ts || bail "start failed"
D=$(dir ts)
sql ts "CREATE EXTENSION pg_sift" \
	"CREATE TABLE tsc (id int PRIMARY KEY, g int NOT NULL, v int NOT NULL, pad text NOT NULL) WITH (autovacuum_enabled = false, fillfactor = 70)" \
	"INSERT INTO tsc SELECT i, i % 10, i, repeat('x', 40) FROM generate_series(1, $ROWS) i" \
	"CREATE INDEX tsc_c ON tsc USING sift_col (id, g, v) WITH (track_changes = 'id', write_buffer_limit = 64)" \
	"VACUUM (FREEZE, ANALYZE) tsc" >/dev/null || bail "setup failed"

cat >"$D/ins.sql" <<EOF
INSERT INTO tsc SELECT $ROWS + 1 + (random() * 4000)::int, 1, 1, 'y' ON CONFLICT DO NOTHING;
EOF
cat >"$D/upd.sql" <<EOF
\set id random(1, $ROWS)
UPDATE tsc SET v = (v + 3) % 100 WHERE id BETWEEN :id AND :id + 150;
UPDATE tsc SET g = (g + 3) % 10 WHERE id BETWEEN :id + 200 AND :id + 260;
DELETE FROM tsc WHERE id BETWEEN :id + 1000 AND :id + 1015;
EOF
echo "VACUUM tsc;" >"$D/vac.sql"
pgbench_bg ts 5 "$SECS" -f "$D/ins.sql@20" -f "$D/upd.sql@10" -f "$D/vac.sql@1"
wait "$PGBENCH_PID"; PRC=$?
clean_run() { ((${1} == 0)) && grep -q "number of failed transactions: 0 " "$2"; }
check "inserts, updates, deletes and VACUUM ran with no failed transaction" clean_run "$PRC" "$D/pgbench.log"
LEFT=$(sql ts "SELECT count(*) FROM tsc")
HEAP=$(sql ts "SET enable_indexscan = off; SET enable_bitmapscan = off; SELECT count(*) FROM tsc")
IDX=$(sql ts "SET enable_seqscan = off; SELECT count(*) FROM tsc")
check "heap and index agree on the remaining rows" test "$LEFT" == "$HEAP" -a "$LEFT" == "$IDX"
GONE=$(sql ts "SELECT count(*) FROM generate_series(1, $ROWS) g(id) WHERE NOT EXISTS (SELECT 1 FROM tsc WHERE tsc.id = g.id)")
IDXGONE=$(sql ts "SET enable_seqscan = off; SELECT count(*) FROM generate_series(1, $ROWS) g(id) WHERE NOT EXISTS (SELECT 1 FROM tsc WHERE tsc.id = g.id)")
check "every committed delete of a seeded row stays gone on the index" test "$GONE" == "$IDXGONE" -a "$GONE" -gt 0
check "the index verifies" test -z "$(sql ts "SELECT sift.col_verify('tsc_c', true)" 2>&1)"
check "the writers left fewer seeded rows than they started with" test "$GONE" -gt 0
finish
