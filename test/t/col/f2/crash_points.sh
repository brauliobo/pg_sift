#!/usr/bin/env bash
# Every durable write of Format 2 that src/core/crash_point.h names and no other test arms, killed at its boundary (sift.test_crash_point, SIGKILL with the WAL flushed): the column deltas of a
# sift_table (appended before the commit; folded before and after the manifest record), the refresh and the drop of a projection, the upload of a part to object storage and the release of its
# pages, and the TTL drop of parts before and after its manifest record. After the restart the relation is sound (sift.check), it answers what the heap holds, and the interrupted operation
# runs again to its end.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
plan 39

p=cpt
node_init "$p" 77 "autovacuum = off
sift.async_maintenance = off
sift.test_create_format1 = off"
node_start "$p" || bail "start failed"
D=$(dir "$p")
STORE=$D/store
SIFT_TMP=$D leak_expect 9 'terminated by signal 9'
sql "$p" "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "setup failed"

# crash TAG SQL...: the statements run with the crash point armed; the server must die at it, and starts again
crash() {
	local tag=$1 pm
	shift
	pm=$(head -1 "$D/data/postmaster.pid")
	sql "$p" "SET sift.test_crash_point = '$tag'" "$@" >/dev/null 2>&1
	wait_for "! kill -0 $pm 2>/dev/null" 60 || bail "$tag: the server was not killed"
	node_start "$p" || bail "$tag: restart failed"
}

# sound REL WANT TAG [CHECKED]: sift.check finds nothing in CHECKED (default REL: a sift_table; the index of a sift_col), the rows of REL and their sum are WANT, and a plan that reads no
# index of it says the same
sound() {
	local rel=$1 want=$2 tag=$3 checked=${4:-$1}
	check "$tag: sift.check finds $checked sound" test "$(sql "$p" "SELECT count(*) FROM sift.check('$checked'::regclass, true)")" == 0
	check "$tag: $rel holds the rows it committed" test "$(sql "$p" "SELECT count(*) || '/' || coalesce(sum(v), 0) FROM $rel")" == "$want"
	check "$tag: a plan without the extension's reads agrees" test "$(sql "$p" "SET sift.enable_agg = off" "SET enable_indexscan = off" \
		"SET enable_indexonlyscan = off" "SET enable_bitmapscan = off" "SELECT count(*) || '/' || coalesce(sum(v), 0) FROM $rel")" == "$want"
}

# the column deltas of a sift_table: a non-key UPDATE of sealed parts appends them at the commit; VACUUM folds them into the parts
table_setup() {
	sql "$p" "DROP TABLE IF EXISTS cd" "CREATE TABLE cd (id bigint, v bigint, pad text) USING sift_table" \
		"INSERT INTO cd SELECT g, g, repeat('p', 30) FROM generate_series(1, 20000) g" "VACUUM (FREEZE) cd" >/dev/null || bail "table setup failed"
}
table_setup
crash f2_col_delta_post_append_pre_commit "UPDATE cd SET v = v + 1 WHERE id % 10 = 0"
sound cd "20000/200010000" f2_col_delta_post_append_pre_commit
sql "$p" "UPDATE cd SET v = v + 1 WHERE id % 10 = 0" >/dev/null
check "f2_col_delta_post_append_pre_commit: the update runs again" test "$(sql "$p" "SELECT sum(v) FROM cd")" == 200012000
for tag in f2_col_delta_fold_pre_p2 f2_col_delta_fold_post_p2; do
	table_setup
	sql "$p" "UPDATE cd SET v = v + 1 WHERE id % 10 = 0" >/dev/null
	crash "$tag" "VACUUM cd"
	sound cd "20000/200012000" "$tag"
	sql "$p" "VACUUM cd" >/dev/null
	check "$tag: the fold runs again" test "$(sql "$p" "SELECT count(*) FROM sift.check('cd'::regclass, true)")" == 0
done

# a projection of a sift_col index: VACUUM refreshes it with the rows written since, and takes out of the directory the one drop_projection removed
proj_setup() {
	sql "$p" "DROP TABLE IF EXISTS ev" "CREATE TABLE ev (id int, k int, v int) WITH (autovacuum_enabled = false)" \
		"CREATE INDEX ev_col ON ev USING sift_col (id, k, v) WITH (key_order = 'id')" "INSERT INTO ev SELECT i, i % 97, i % 7 FROM generate_series(1, 4000) i" \
		"SELECT sift.create_projection('ev_col', 'by_k', 'ORDER BY k, id')" "VACUUM ev" >/dev/null || bail "projection setup failed"
}
proj_setup
crash f2_proj_refresh_post_p1_pre_p2 "INSERT INTO ev SELECT i, i % 97, i % 7 FROM generate_series(4001, 6000) i" "VACUUM ev"
sound ev "6000/$(sql "$p" "SELECT sum(i % 7) FROM generate_series(1, 6000) i")" f2_proj_refresh_post_p1_pre_p2 ev_col
sql "$p" "VACUUM ev" >/dev/null
check "f2_proj_refresh_post_p1_pre_p2: the refresh runs again and the projection is ready" \
	test "$(sql "$p" "SELECT state FROM sift.secondary_projections WHERE name = 'by_k'")" == ready
proj_setup
crash f2_proj_drop_post_p2 "SELECT sift.drop_projection('ev_col', 'by_k')" "VACUUM ev"
sound ev "4000/$(sql "$p" "SELECT sum(i % 7) FROM generate_series(1, 4000) i")" f2_proj_drop_post_p2 ev_col
sql "$p" "VACUUM ev" >/dev/null
check "f2_proj_drop_post_p2: the projection is gone" test "$(sql "$p" "SELECT count(*) FROM sift.secondary_projections WHERE name = 'by_k'")" == 0

# a part older than the policy goes to object storage (a directory here) in VACUUM: uploaded, then its pages released by the manifest record. The store holds no object that is
# neither a part a commit names (sift.tier_status) nor marked by a sweep as an orphan, which it deletes once the grace has passed
named_objects() { sql "$p" "SELECT substr(location, 8) FROM sift.tier_status"; }
store_tracked() {
	local named o
	named=$(named_objects)
	while IFS= read -r o; do
		grep -qxF "$o" <<<"$named" || compgen -G "$o.orphan-*" >/dev/null || { diag "an object no commit names and no sweep marked: $o"; return 1; }
	done < <(find "$STORE" -name '*.siftpart')
}
tier_setup() {
	rm -rf "$STORE"
	sql "$p" "DROP TABLE IF EXISTS tr" "CREATE TABLE tr (id int8, ts timestamp NOT NULL, v int) USING sift_table" \
		"INSERT INTO tr SELECT i, timestamp '2020-01-01' + i * interval '1 hour', i % 100 FROM generate_series(1, 5000) i" "VACUUM (FREEZE) tr" \
		"SELECT sift.set_tier_policy('tr', 'file://$STORE', '30 days')" >/dev/null || bail "tier setup failed"
}
for tag in f2_tier_upload_post_remote_pre_commit f2_tier_evict_post_p2; do
	tier_setup
	crash "$tag" "VACUUM tr"
	[[ $tag != f2_tier_upload_* ]] || check "$tag: the object is in the store and no commit names it" \
		test "$(find "$STORE" -name '*.siftpart' | wc -l)/$(named_objects | wc -w)" == 1/0
	sound tr "5000/247500" "$tag"
	sql "$p" "VACUUM tr" >/dev/null
	check "$tag: the move runs again" test "$(sql "$p" "SELECT count(*) || '/' || sum(v) FROM tr")" == "5000/247500"
	check "$tag: every object of the store is named by a commit or marked as an orphan" store_tracked
done

# parts past the TTL are dropped by VACUUM (all of them here: the rows are of 2020): the manifest record drops them, before it the parts are all there, after it all gone
for tag in f2_ttl_drop_pre_p2 f2_ttl_drop_post_p2; do
	sql "$p" "DROP TABLE IF EXISTS tl" "CREATE TABLE tl (id int8, ts timestamp NOT NULL, v int) USING sift_table" \
		"INSERT INTO tl SELECT i, timestamp '2020-01-01' + i * interval '1 hour', i % 100 FROM generate_series(1, 5000) i" "VACUUM (FREEZE) tl" \
		"SELECT sift.set_ttl('tl', 'ts', interval '30 days')" >/dev/null || bail "ttl setup failed"
	crash "$tag" "VACUUM tl"
	want=$([[ $tag == *pre_p2 ]] && echo 5000/247500 || echo 0/0)
	sound tl "$want" "$tag"
	sql "$p" "VACUUM tl" >/dev/null
	check "$tag: the drop runs again and drops every expired row" test "$(sql "$p" "SELECT count(*) FROM tl")" == 0
done
finish
