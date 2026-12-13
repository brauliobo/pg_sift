#!/usr/bin/env bash
# Format 2 quarantine persists its SQLSTATE and first-cause reason on block 0 across restarts,
# preserving diagnosis in sift.status(), sift.health(), sift.quarantine, and sift._quarantine().
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 9
node_init p 73 "autovacuum = off
sift.test_create_format1 = off
sift.on_corruption = quarantine"
node_start p || bail "start failed"

sql p "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" \
	"CREATE TABLE items (id int, grp int)" \
	"INSERT INTO items SELECT i, i % 7 FROM generate_series(1, 5000) i" \
	"CREATE INDEX items_idx ON items USING sift_col (id, grp)" \
	"ANALYZE items" >/dev/null || bail "setup failed"

# Corrupt block 3 and trigger quarantine via a scan.
sql p "SELECT sift._test_poke('items_idx', 3, 8176, 9, 2)" "CHECKPOINT" >/dev/null || bail "poke failed"
out=$(sql p "SELECT count(*) FROM items WHERE grp = 3" 2>&1) || true
check "initial scan fails with corruption" grep -q 'XX002\|corrupted' <<<"$out"

flagged() { [[ $(sql p "SELECT persisted FROM sift.quarantine WHERE index = 'items_idx'::regclass") == t ]]; }
check "quarantine flag is persisted on metapage" wait_for flagged 30

orig_code=$(sql p "SELECT error_code FROM sift._quarantine() WHERE index = 'items_idx'::regclass")
orig_reason=$(sql p "SELECT reason FROM sift._quarantine() WHERE index = 'items_idx'::regclass")
check "pre-restart SQLSTATE is XX002 and reason is non-empty" test "$orig_code" == "XX002" -a -n "$orig_reason"

node_stop p
node_start p || bail "restart failed"

# Immediately after restart (before any write/skip populates shared memory):
st_reason=$(sql p "SELECT quarantine_reason FROM sift.status('items_idx')")
check "after restart sift.status() preserves quarantine_reason" test "$st_reason" == "$orig_reason"

hl_detail=$(sql p "SELECT detail FROM sift.health('items_idx') WHERE check_name = 'index_quarantined'")
check "after restart sift.health() preserves original reason" test "$hl_detail" == "Quarantined: $orig_reason"

# A write skips the quarantined index and populates the in-memory registry (sift._quarantine()):
sql p "INSERT INTO items VALUES (5001, 3)" >/dev/null || bail "insert failed"
raw_row=$(sql p "SELECT error_code || '|' || reason FROM sift._quarantine() WHERE index = 'items_idx'::regclass")
check "after restart + skipped write sift._quarantine() preserves SQLSTATE and reason" test "$raw_row" == "$orig_code|$orig_reason"

st_reason_after=$(sql p "SELECT quarantine_reason FROM sift.status('items_idx')")
check "after skipped write sift.status() still preserves quarantine_reason" test "$st_reason_after" == "$orig_reason"

hl_detail_after=$(sql p "SELECT detail FROM sift.health('items_idx') WHERE check_name = 'index_quarantined'")
check "after skipped write sift.health() still preserves original reason" test "$hl_detail_after" == "Quarantined: $orig_reason"

sql p "REINDEX INDEX items_idx" >/dev/null || bail "REINDEX failed"
check "REINDEX clears quarantine state" test "$(sql p "SELECT count(*) FROM sift.quarantine WHERE index = 'items_idx'::regclass")" == 0
finish
