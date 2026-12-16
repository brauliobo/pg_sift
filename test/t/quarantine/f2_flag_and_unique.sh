#!/usr/bin/env bash
# Phase 1A P0 quarantine regression checks:
# 1. Persisted F2 quarantine flags on sift_col and sift_preagg survive server restart and are
#    visible immediately on cold start in sift.quarantine and sift.status() before any query.
# 2. Quarantined UNIQUE indexes (sift_col and sift BM25) refuse writes with an error and
#    REINDEX hint both before and after restart, never silently allowing duplicate keys.
# 3. Unsupported future capability / ro_compat flags fail with feature_not_supported (0A000)
#    and never quarantine a healthy index.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 23
node_init p 74 "autovacuum = off
sift.test_create_format1 = off
sift.on_corruption = quarantine"
node_start p || bail "start failed"

sql p "CREATE EXTENSION pg_sift" "CREATE EXTENSION pg_sift_test" \
	"CREATE TABLE items (id int, grp int, val int)" \
	"INSERT INTO items SELECT i, i % 7, i % 100 FROM generate_series(1, 5000) i" \
	"CREATE INDEX items_col ON items USING sift_col (id, grp, val)" \
	"CREATE INDEX items_pa ON items USING sift_preagg (grp) WITH (measures = 'count(*), sum(val)', base = 'items_col')" \
	"ANALYZE items" \
	"CREATE TABLE uniq_col_t (k int, v int)" \
	"INSERT INTO uniq_col_t SELECT i, i * 10 FROM generate_series(1, 2000) i" \
	"CREATE UNIQUE INDEX uniq_col_idx ON uniq_col_t USING sift_col (k) INCLUDE (v)" \
	"ANALYZE uniq_col_t" \
	"CREATE TABLE uniq_bm25_t (id int, body text)" \
	"INSERT INTO uniq_bm25_t SELECT i, 'token_' || i || ' common' FROM generate_series(1, 500) i" \
	"CREATE UNIQUE INDEX uniq_bm25_idx ON uniq_bm25_t USING sift (body)" \
	"ANALYZE uniq_bm25_t" \
	"CREATE TABLE cap_t (id int, grp int)" \
	"INSERT INTO cap_t SELECT i, i % 5 FROM generate_series(1, 1000) i" \
	"CREATE INDEX cap_idx ON cap_t USING sift_col (id, grp)" \
	"CREATE INDEX cap_ro_idx ON cap_t USING sift_col (grp, id)" \
	"ANALYZE cap_t" >/dev/null || bail "setup failed"

# --- 1. Quarantine F2 sift_preagg and sift_col, wait for persisted metapage flags ---
pa_blk=$(sql p "SELECT b FROM generate_series(1, pg_relation_size('items_pa') / 8192 - 1) b, LATERAL sift._test_page('items_pa', b) p WHERE p.type IN (14, 15, 50) ORDER BY b DESC LIMIT 1")
test -n "$pa_blk" || bail "could not locate items_pa metadata block"
sql p "SELECT sift._test_poke('items_pa', $pa_blk, 8176, 9, 2)" "CHECKPOINT" >/dev/null || bail "poke items_pa failed"
sql p "SET sift.agg_force = on; SELECT grp, count(*), sum(val) FROM items GROUP BY grp ORDER BY grp" >/dev/null 2>&1 || true

persisted() { [[ $(sql p "SELECT persisted FROM sift.quarantine WHERE index = '$1'::regclass") == t ]]; }
check "sift_preagg quarantine flag persists on metapage" wait_for "persisted items_pa" 30
pa_reason=$(sql p "SELECT reason FROM sift._quarantine() WHERE index = 'items_pa'::regclass")
check "sift_preagg pre-restart reason is non-empty" test -n "$pa_reason"

sql p "SELECT sift._test_poke('items_col', 3, 8176, 9, 2)" "CHECKPOINT" >/dev/null || bail "poke items_col failed"
out=$(sql p "SELECT count(*) FROM items WHERE grp = 3" 2>&1) || true
check "sift_col scan fails once with corruption" grep -q 'XX002\|corrupted' <<<"$out"
check "sift_col quarantine flag persists on metapage" wait_for "persisted items_col" 30
col_reason=$(sql p "SELECT reason FROM sift._quarantine() WHERE index = 'items_col'::regclass")
check "sift_col pre-restart reason is non-empty" test -n "$col_reason"

# --- 2. Quarantine UNIQUE sift_col and UNIQUE sift BM25 indexes ---
sql p "SELECT sift._test_poke('uniq_col_idx', 3, 8176, 9, 2)" "CHECKPOINT" >/dev/null || bail "poke uniq_col_idx failed"
out=$(sql p "SELECT count(*) FROM uniq_col_t WHERE k = 1" 2>&1) || true
check "UNIQUE sift_col scan fails once with corruption" grep -q 'XX002\|corrupted' <<<"$out"
check "UNIQUE sift_col quarantine flag persists" wait_for "persisted uniq_col_idx" 30

out=$(sql p "INSERT INTO uniq_col_t VALUES (1, 999)" 2>&1) || true
check "UNIQUE sift_col refuses duplicate insert before restart" grep -q 'is quarantined.*uniqueness' <<<"$out"
check "UNIQUE sift_col error includes REINDEX hint" grep -q 'REINDEX INDEX' <<<"$out"
check "UNIQUE sift_col prevented duplicate key insertion before restart" test "$(sql p "SELECT count(*) FROM uniq_col_t WHERE k = 1")" == 1

sql p "SELECT sift._test_poke('uniq_bm25_idx', 2, 8176, 9, 2)" "CHECKPOINT" >/dev/null || bail "poke uniq_bm25_idx failed"
out=$(sql p "SELECT count(*) FROM uniq_bm25_t WHERE body @@> 'common'" 2>&1) || true
check "UNIQUE sift BM25 scan fails once with corruption" grep -q 'XX002\|corrupted' <<<"$out"
check "UNIQUE sift BM25 quarantine flag persists" wait_for "persisted uniq_bm25_idx" 30

out=$(sql p "INSERT INTO uniq_bm25_t VALUES (1, 'token_1 common')" 2>&1) || true
check "UNIQUE sift BM25 refuses duplicate insert before restart" grep -q 'is quarantined.*uniqueness' <<<"$out"
check "UNIQUE sift BM25 prevented duplicate key insertion before restart" test "$(sql p "SELECT count(*) FROM uniq_bm25_t WHERE id = 1")" == 1

# --- Cold restart: verify persisted F2 flags and UNIQUE write refusal immediately ---
node_stop p
node_start p || bail "restart failed"

check "cold start: sift.quarantine immediately lists items_col and items_pa" \
	test "$(sql p "SELECT count(*) FROM sift.quarantine WHERE index IN ('items_col'::regclass, 'items_pa'::regclass) AND persisted")" == 2
check "cold start: sift.status() preserves items_col quarantine and reason" \
	test "$(sql p "SELECT quarantined || '|' || coalesce(quarantine_reason, '') FROM sift.status('items_col')")" == "true|$col_reason"
check "cold start: sift.status() preserves items_pa quarantine and reason" \
	test "$(sql p "SELECT quarantined || '|' || coalesce(quarantine_reason, '') FROM sift.status('items_pa')")" == "true|$pa_reason"

out=$(sql p "INSERT INTO uniq_col_t VALUES (1, 888)" 2>&1) || true
check "cold start: UNIQUE sift_col refuses duplicate insert via persisted flag" \
	grep -q 'is quarantined.*uniqueness' <<<"$out"
check "cold start: UNIQUE sift_col kept key unique" \
	test "$(sql p "SELECT count(*) FROM uniq_col_t WHERE k = 1")" == 1

out=$(sql p "INSERT INTO uniq_bm25_t VALUES (1, 'token_1 common')" 2>&1) || true
check "cold start: UNIQUE sift BM25 refuses duplicate insert via persisted flag" \
	grep -q 'is quarantined.*uniqueness' <<<"$out"
check "cold start: UNIQUE sift BM25 kept key unique" \
	test "$(sql p "SELECT count(*) FROM uniq_bm25_t WHERE id = 1")" == 1

# REINDEX restores UNIQUE enforcement
sql p "REINDEX INDEX uniq_col_idx" "REINDEX INDEX uniq_bm25_idx" >/dev/null || bail "REINDEX failed"
sql p "INSERT INTO uniq_col_t VALUES (9999, 1)" "INSERT INTO uniq_bm25_t VALUES (9999, 'fresh')" >/dev/null || bail "insert after REINDEX failed"

# --- 3. Unsupported future capability / ro_compat flags NEVER quarantine ---
sql p "CREATE FUNCTION public.test_set_meta_flags(regclass, bigint, bigint) RETURNS void AS 'pg_sift', 'sift_test_f2_set_meta_flags' LANGUAGE C STRICT" \
	"SELECT public.test_set_meta_flags('cap_idx', (1::bigint << 62), 0)" >/dev/null || bail "set compat flag failed"
out=$(sql p "SELECT count(*) FROM sift.parts('cap_idx')" 2>&1) || true
check "unknown compat bit raises feature_not_supported without quarantining" \
	test "$(grep -c 'needs features this pg_sift does not have' <<<"$out")" -ge 1 \
	-a "$(sql p "SELECT count(*) FROM sift.quarantine WHERE index = 'cap_idx'::regclass")" == 0 \
	-a "$(sql p "SELECT sift._meta_quarantined('cap_idx'::regclass)")" == f

sql p "DROP INDEX cap_idx" "SELECT public.test_set_meta_flags('cap_ro_idx', 0, (1::bigint << 62))" >/dev/null || bail "set ro_compat flag failed"
out=$(sql p "INSERT INTO cap_t VALUES (9999, 1)" 2>&1) || true
check "unknown ro_compat bit refuses write without quarantining" \
	test "$(grep -c 'can be read but not written' <<<"$out")" -ge 1 \
	-a "$(sql p "SELECT count(*) FROM sift.quarantine WHERE index = 'cap_ro_idx'::regclass")" == 0 \
	-a "$(sql p "SELECT quarantined FROM sift.status('cap_ro_idx')")" == f

finish
