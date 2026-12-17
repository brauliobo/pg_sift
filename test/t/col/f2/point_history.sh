#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
plan 3
node_init hist 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off"
node_start hist || bail "start"
sql hist "CREATE EXTENSION pg_sift" \
	"CREATE TABLE events(id int PRIMARY KEY, counter_a int NOT NULL, body text)" \
	"INSERT INTO events SELECT i,i,'a' FROM generate_series(1,32768) i" \
	"CREATE INDEX events_col ON events USING sift_col(id,counter_a,body) WITH (key_order='id',track_changes='id',preagg='off')" \
	"VACUUM (FREEZE, ANALYZE) events" >/dev/null || bail "setup"

blocks() { sql hist "SELECT idx_blks_read+idx_blks_hit FROM pg_statio_user_indexes WHERE indexrelname='events_col'"; }
measure() {
	local before after result label=$1 query=$2
	shift 2
	before=$(blocks) || bail "stats"
	result=$(sql hist "$@" "BEGIN" "EXPLAIN (ANALYZE, TIMING OFF) $query" "ROLLBACK") || bail "probe"
	if [[ $label == aggregate ]]; then
		grep -q 'Index: events_col' <<<"$result" || bail "expected column aggregate"
	fi
	after=$(blocks) || bail "stats"
	touched=$((after-before))
	diag "$n unrelated updates, $label, index blocks $touched, $(grep 'Execution Time' <<<"$result")"
}

last=0
for n in 0 128 512 2048; do
	for ((i=last+1; i<=n; i++)); do
		echo "UPDATE events SET body=repeat(md5(id::text),32) WHERE id=$i;"
	done | sql hist >/dev/null || bail "churn"
	last=$n
	measure SELECT "SELECT counter_a FROM events WHERE id=30000"
	((n)) || base_read=$touched
	read_blocks=$touched
	measure aggregate "SELECT sum(counter_a) FROM events WHERE id=30000" "SET sift.agg_force=on" "SET enable_seqscan=off"
	((n)) || base_agg=$touched
	agg_blocks=$touched
	measure UPDATE "UPDATE events SET counter_a=-id WHERE id=30000"
	((n)) || base_write=$touched
done
check "primary key read stays bounded" test "$read_blocks" -le "$((base_read+8))"
check "column aggregate by primary key stays bounded" test "$agg_blocks" -le "$((base_agg+32))"
check "point write stays bounded" test "$touched" -le "$((base_write+32))"
finish
