#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 2
node_init exit_slots 1 "max_parallel_maintenance_workers = 2
sift.test_create_format1 = off"
node_start exit_slots || bail "start failed"
sql exit_slots "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension setup failed"
claim="CREATE FUNCTION pg_temp.claim() RETURNS bool AS 'pg_sift', 'sift_test_tid_lease_claiming' LANGUAGE C"
check "one backend uses maintenance, storage and aggregate features before registering many exit callbacks" test "$(sql exit_slots \
	"CREATE TABLE events (id int, payload jsonb)" \
	"CREATE UNIQUE INDEX events_idx ON events USING sift_col (id)" \
	"SET sift.test_create_format1 = on" "CREATE TABLE orders (id int, item int) USING sift_table" \
	"CREATE TABLE items (id int, item int)" "CREATE INDEX items_idx ON items USING sift_col (id, item)" \
	"INSERT INTO events SELECT i, jsonb_build_object('item', i) FROM generate_series(1, 96) i" \
	"INSERT INTO orders SELECT i, i FROM generate_series(1, 96) i" \
	"INSERT INTO items SELECT i, i FROM generate_series(1, 96) i" \
	"VACUUM events" "VACUUM orders" "VACUUM items" \
	"SELECT count(*) FROM events JOIN orders USING (id)" \
	"$claim" "SELECT count(*) FILTER (WHERE pg_temp.claim()) FROM generate_series(1, 64)")" = $'96\n64'
check "the next backend sees no leases left in claiming state" test "$(sql exit_slots \
	"CREATE FUNCTION pg_temp.claims() RETURNS int AS 'pg_sift', 'sift_test_tid_lease_claims' LANGUAGE C" \
	"SELECT pg_temp.claims()")" = 0
finish
