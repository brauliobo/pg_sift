#!/usr/bin/env bash
# Slice-slack deduplication and single-pass derived health evidence:
# 1) Granule slices sharing a physical payload generation count payload slack once per generation.
# 2) sift.health() and sift.indexes inspect each derived relation once (no double pass via derived_lag).
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 6

node_init n 2 "autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off
sift.test_limits = 'f2_granule_rows=64'"
node_start n || bail "node start failed"

sql n "CREATE EXTENSION pg_sift_test CASCADE" \
	"CREATE TABLE facts (id int PRIMARY KEY, grp int NOT NULL, cat text NOT NULL, m1 int NOT NULL)" \
	"INSERT INTO facts SELECT g, (g % 8) + 1, 'c' || ((g / 8) % 4), (g % 97) + 1 FROM generate_series(0, 16383) g" \
	"VACUUM (FREEZE, ANALYZE) facts" \
	"CREATE INDEX facts_col ON facts USING sift_col (id, grp, cat, m1) WITH (key_order = 'id', preagg = 'off', track_changes = 'id')" \
	"CREATE INDEX facts_pa ON facts USING sift_preagg (grp, cat) WITH (granularity = 'granule', measures = 'sum(m1)', refresh = 'manual')" >/dev/null || bail "setup failed"

# Split the single 256-granule physical payload into 3 slices (+ 2 rebuilt single-granule payloads) in one session
# so dir stats confirm slice reuse, and verify slack_bytes matches unique physical generations (not slice count).
out=$(sql n \
	"SELECT sift._test_f2_preagg_dir_stats(true)" \
	"DELETE FROM facts WHERE id = $((128 * 64))" \
	"VACUUM facts" \
	"SELECT * FROM sift.maintain('facts_pa')" \
	"DELETE FROM facts WHERE id = $((200 * 64))" \
	"VACUUM facts" \
	"SELECT * FROM sift.maintain('facts_pa')" \
	"WITH ds AS (
		SELECT summary_granules_reused FROM sift._test_f2_preagg_dir_stats(false)
	), p AS (
		SELECT DISTINCT part_gen, bytes FROM sift.parts('facts_pa') WHERE bytes > 0
	), expected AS (
		SELECT count(*) AS n_gens,
		       coalesce(sum((((bytes + 8191) / 8192) * 8192) - bytes), 0) AS expected_slack
		FROM p
	), st AS (
		SELECT size_bytes, data_bytes, meta_bytes, free_bytes, slack_bytes
		FROM sift.status('facts_pa')
	)
	SELECT ds.summary_granules_reused >= 500,
	       e.n_gens = 3,
	       st.slack_bytes = e.expected_slack,
	       st.data_bytes + st.free_bytes + st.slack_bytes <= st.size_bytes,
	       st.meta_bytes >= 0
	FROM ds, expected e, st" | tail -n 1)
check "sliced derived payload counts slack once per physical generation (not per slice)" test "$out" == "t|t|t|t|t"

# Dirty one granule so derived_lag is active, then verify sift.health() and sift.indexes each do a single pass.
sql n "DELETE FROM facts WHERE id = 640" "VACUUM facts" >/dev/null || bail "dirty granule failed"

out=$(sql n "SELECT count(*) FROM sift.health('facts_pa') WHERE check_name = 'derived_lag'")
check "dirty derived index still reports derived_lag in sift.health" test "$out" == "1"

# Verify single-pass in sift.health('facts_pa'): buffer fetches on facts_pa must match sift.status('facts_pa')
# (a double pass via sift_internal.derived_lag would fetch 2x as many blocks of facts_pa).
pa_blocks() { sql n "SELECT pg_stat_get_blocks_fetched('facts_pa'::regclass) + pg_stat_get_blocks_hit('facts_pa'::regclass)"; }
sql n "SELECT * FROM sift.status('facts_pa')" >/dev/null
b0=$(pa_blocks)
sql n "SELECT * FROM sift.status('facts_pa')" >/dev/null
b1=$(pa_blocks)
sql n "SELECT * FROM sift.health('facts_pa')" >/dev/null
b2=$(pa_blocks)
b_status=$((b1 - b0))
b_health=$((b2 - b1))
out="status=$b_status health=$b_health"
check "sift.health('facts_pa') performs a single pass matching sift.status('facts_pa')" \
	test "$b_status" -gt 0 -a "$b_health" -eq "$b_status"

# Same single-pass invariant for sift.indexes vs sift.status().
b0=$(pa_blocks)
sql n "SELECT * FROM sift.status()" >/dev/null
b1=$(pa_blocks)
sql n "SELECT * FROM sift.indexes" >/dev/null
b2=$(pa_blocks)
b_status=$((b1 - b0))
b_indexes=$((b2 - b1))
out="status=$b_status indexes=$b_indexes"
check "sift.indexes performs a single pass matching sift.status()" \
	test "$b_status" -gt 0 -a "$b_indexes" -eq "$b_status"

# Verify backwards-compat fallback when health_over receives JSONB without derived_lag key.
out=$(sql n "
	SELECT count(*) FROM sift_internal.health_over(
		(SELECT coalesce(jsonb_agg(to_jsonb(s) || jsonb_build_object('relation', s.relation::oid, 'table_name', s.table_name::oid)), '[]')
		 FROM sift.status('facts_pa') s),
		'facts_pa'::regclass
	) WHERE check_name = 'derived_lag'
")
check "health_over fallback still detects derived_lag when caller passes legacy status JSONB" test "$out" == "1"

# Maintain clears lag and sift.health reports 0 derived_lag rows.
sql n "SELECT * FROM sift.maintain('facts_pa')" >/dev/null || bail "final maintain failed"
out=$(sql n "SELECT count(*) FROM sift.health('facts_pa') WHERE check_name = 'derived_lag'")
check "after maintain, derived_lag clears cleanly" test "$out" == "0"

finish
