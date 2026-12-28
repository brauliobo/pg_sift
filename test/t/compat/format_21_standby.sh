#!/usr/bin/env bash
# Format 2.1 streaming hot-standby replication & WAL replay parity:
# exercises Format 2.0 -> 2.1 in-place upgrade, log-structured manifest, custom-RMGR L0/pend_del,
# sift_table vblock recycle, Format 1.10 64-bit BM25 + inline wbuf positions, and inline SIFT_PROJ_AGG
# (INSERT, UPDATE, DELETE, ROLLBACK) on primary, catches up hot standby, and asserts zero WAL errors
# and bit-exact query parity between primary and standby.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
plan 18

p=f21_primary
s=f21_standby
node_init "$p" 92 "wal_level = replica
max_wal_senders = 4
autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.test_create_format1 = off
sift.format_version = '2.0'"
node_start "$p" || bail "primary start failed"

sql "$p" "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"
sql "$p" "
CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, dim_id int NOT NULL, metric int NOT NULL, label text NOT NULL);
INSERT INTO facts SELECT i, 1 + (i % 30), i % 6, (i * 11) % 400, 'l' || (i % 15) FROM generate_series(1, 2000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, dim_id, metric, label) WITH (key_order = 'entity_id');

CREATE TABLE items (id int PRIMARY KEY, dim_id int NOT NULL, metric int NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO items SELECT i, i % 6, (i * 5) % 250 FROM generate_series(1, 2000) i;
SELECT sift.promote('items');

CREATE TABLE docs (id int PRIMARY KEY, body text NOT NULL);
INSERT INTO docs SELECT i, 'columnar search engine doc' || (i % 20) FROM generate_series(1, 200) i;
CREATE INDEX docs_bm25 ON docs USING sift (body);
" >/dev/null || bail "2.0 primary setup failed"

node_clone "$p" "$s" 93 "hot_standby_feedback = on"
node_start "$s" || bail "standby start failed"
check "standby catches up on Format 2.0 baseline" catchup "$p" "$s"

# Switch primary default to Format 2.1 and exercise all 6 Format 2.1 WAL operations
sed -i.bak "/sift\.format_version/d" "$(dir "$p")/data/postgresql.conf"
rm -f "$(dir "$p")/data/postgresql.conf.bak"
pg_ctl -D "$(dir "$p")/data" reload >/dev/null || bail "primary reload failed"

# 1. In-place 2.0 -> 2.1 upgrade (sift_col, sift_table, BM25 1.9 -> 1.10)
# 2. Log-structured manifest + custom-RMGR L0 writes & promote + unpromoted L0 slab tail
# 3. Custom-RMGR pend_del (DELETE + UPDATE)
# 4. Vblock recycle on items (DELETE + VACUUM + re-INSERT)
# 5. Format 1.10 64-bit BM25 promoted segment + unpromoted inline-position wbuf rows
# 6. Derived preaggregate index (sift_preagg) on sift_table (INSERT, UPDATE, DELETE, rolled-back INSERT)
sql "$p" \
	"SET sift.format_version = '2.1'" \
	"SELECT sift._test_f2_upgrade_format('facts_col', 1, 0)" \
	"SELECT sift._test_f2_upgrade_format('items', 1, 0)" \
	"SELECT sift._test_bm25_upgrade_format('docs_bm25')" \
	"INSERT INTO facts SELECT i, 1 + (i % 30), i % 6, (i * 11) % 400, 'l' || (i % 15) FROM generate_series(2001, 2800) i" \
	"SELECT sift.promote('facts_col')" \
	"INSERT INTO facts SELECT i, 1 + (i % 30), i % 6, (i * 11) % 400, 'tail' || (i % 5) FROM generate_series(2801, 2840) i" \
	"DELETE FROM facts WHERE id % 19 = 0" \
	"UPDATE facts SET metric = metric + 7 WHERE id % 23 = 0" \
	"DELETE FROM items WHERE id <= 1000" \
	"VACUUM items" \
	"INSERT INTO items SELECT i, i % 6, (i * 3) % 200 FROM generate_series(2001, 3200) i" \
	"UPDATE items SET metric = metric + 5 WHERE id % 17 = 0" \
	"INSERT INTO docs SELECT i, 'columnar search f21 doc' || (i % 20) FROM generate_series(201, 360) i" \
	"SELECT sift.promote('docs_bm25')" \
	"INSERT INTO docs SELECT i, 'columnar search wbuf phrase' || (i % 10) FROM generate_series(361, 390) i" \
	"CREATE FUNCTION fdocs_text(title text, body text) RETURNS text LANGUAGE sql IMMUTABLE AS \$\$ SELECT coalesce(title, '') || chr(29) || coalesce(body, '') \$\$" \
	"CREATE TABLE fdocs (id int PRIMARY KEY, title text NOT NULL, body text NOT NULL)" \
	"CREATE INDEX fdocs_bm25 ON fdocs USING sift (fdocs_text(title, body)) WITH (fields = 'title,body')" \
	"INSERT INTO fdocs SELECT i, 'field header title' || (i % 7), 'wbuf body doc' || (i % 11) FROM generate_series(1, 40) i" \
	"RESET sift.format_version" \
	"CREATE TABLE event_facts (id int, entity_id int, event_date timestamp, metric bigint) USING sift_table WITH (autovacuum_enabled = false)" \
	"CREATE INDEX daily_metrics ON event_facts USING sift_preagg (entity_id, date_trunc('day', event_date)) WITH (granularity = 'part', measures = 'count(*), sum(metric)')" \
	"INSERT INTO event_facts SELECT g, g % 10, timestamp '2026-01-01 00:00:00' + ((g % 20) * interval '1 day') + ((g % 12) * interval '1 hour'), g % 100 FROM generate_series(1, 3000) g" \
	"VACUUM event_facts" \
	"UPDATE event_facts SET metric = metric + 10 WHERE id % 20 = 0" \
	"DELETE FROM event_facts WHERE id % 25 = 0" \
	"BEGIN; INSERT INTO event_facts SELECT 9000 + g, g % 10, timestamp '2026-01-05 12:00:00', 500 FROM generate_series(1, 100) g; ROLLBACK;" \
	"CREATE FUNCTION _part_dyn_inspect(rel regclass, probe_key text, probe_lo int8, probe_hi int8, probe_val int8, probe_str text) RETURNS TABLE(n_dyn_parts int4, total_rows int4, max_subcols int4, max_distinct_keys int4, mixed_subcols int4, blob_values int4, subcol_bytes int8, residual_bytes int8, zone_pruned int4, skip_i64_pruned int4, skip_str_pruned int4, recon_ok bool) AS 'pg_sift', 'sift_test_part_dyn_inspect' LANGUAGE C STRICT" \
	"SET sift.test_limits = 'f2_granule_rows=256'; CREATE TABLE facts_dyn (id int PRIMARY KEY, metrics jsonb NOT NULL) USING sift_table WITH (autovacuum_enabled = false); INSERT INTO facts_dyn SELECT i, jsonb_build_object('score', CASE WHEN i <= 512 AND i % 17 = 0 THEN to_jsonb('mixed_' || i) WHEN i <= 512 AND i % 29 = 0 THEN to_jsonb(true) ELSE to_jsonb(i * 10) END, 'tag', CASE WHEN i % 11 = 0 THEN to_jsonb(i) ELSE to_jsonb('cat_' || (i % 8)) END, 'blob', CASE WHEN i <= 600 AND i % 60 = 0 THEN to_jsonb(repeat('Z', 6144)) ELSE to_jsonb('s' || i) END, 'k_' || ((i * 7) % 1000), i) FROM generate_series(1, 2048) i; SELECT sift.promote('facts_dyn'); RESET sift.test_limits;" \
	"INSERT INTO facts_dyn SELECT i, jsonb_build_object('score', i * 10, 'tag', 'cat_' || (i % 8), 'blob', CASE WHEN i % 40 = 0 THEN repeat('W', 6144) ELSE 'l0_' || i END, 'l0_only', true) FROM generate_series(2049, 2148) i" \
	"DELETE FROM facts_dyn WHERE id % 23 = 0" \
	"UPDATE facts_dyn SET metrics = jsonb_set(metrics, '{updated}', 'true'::jsonb) WHERE id <= 512 AND id % 31 = 0" \
	"DELETE FROM facts_dyn WHERE id % 37 = 0" >/dev/null || bail "Format 2.1 primary writes failed"

# Exercise chained waiting SIFT_XLOG_PD_APPEND under concurrent snapshot on primary
psql -X -qAt -U postgres -h "$(dir "$p")/sock" -p "$(port "$p")" -d postgres >/dev/null 2>&1 <<SQL &
BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT count(*) FROM facts_dyn;
SELECT pg_sleep(10);
COMMIT;
SQL
snap_pid=$!
wait_for "[[ \$(sql \"$p\" \"SELECT count(*) FROM pg_stat_activity WHERE query LIKE '%pg_sleep(10)%' AND pid <> pg_backend_pid()\") -ge 1 ]]" 10 || bail "primary snapshot holder failed"
sql "$p" \
	"SET sift.test_limits = 'f2_granule_rows=256'" \
	"DELETE FROM facts_dyn WHERE id BETWEEN 100 AND 180" \
	"UPDATE facts_dyn SET metrics = jsonb_set(metrics, '{chain_upd}', '1'::jsonb) WHERE id BETWEEN 200 AND 240" \
	"SELECT sift.maintain('facts_dyn')" \
	"DELETE FROM facts_dyn WHERE id BETWEEN 250 AND 290" >/dev/null || bail "chained pend_del primary write failed"
sql "$p" "SELECT pg_cancel_backend(pid) FROM pg_stat_activity WHERE query LIKE '%pg_sleep(10)%' AND pid <> pg_backend_pid()" >/dev/null
wait "$snap_pid" 2>/dev/null || true

check "standby catches up after all Format 2.1 WAL operations including SEC_DYN_JSONB + L0/pend_del" catchup "$p" "$s"

check "standby sees facts_col at 2.1 with mixed 2.0 + 2.1 parts" test "$(sql "$s" "SELECT (SELECT major || '.' || minor FROM sift.index_format('facts_col')) = '2.1' AND (SELECT count(*) FILTER (WHERE hdr_version = 1) > 0 AND count(*) FILTER (WHERE hdr_version = 2) > 0 FROM sift._test_f2_part_versions('facts_col'))")" == "t"
check "standby sees items at 2.1" test "$(sql "$s" "SELECT major || '.' || minor FROM sift.index_format('items')")" == "2.1"
check "standby sees docs_bm25 with mixed 1.9 + 1.11 segments" test "$(sql "$s" "SELECT (count(*) FILTER (WHERE format <= 9) > 0 AND count(*) FILTER (WHERE format >= 10) > 0) FROM sift._test_segment_formats('docs_bm25') WHERE kind = 'immutable'")" == "t"
check "standby sees derived sift_preagg daily_metrics populated" test "$(sql "$s" "SELECT state = 'ready' AND live_rows > 0 FROM sift.status('daily_metrics')")" == "t"
check "standby sees facts_dyn SEC_DYN_JSONB parts with recon + zone/skip pruning" test "$(sql "$s" "SELECT n_dyn_parts >= 1 AND recon_ok AND zone_pruned > 0 AND skip_i64_pruned > 0 AND blob_values >= 8 FROM _part_dyn_inspect('facts_dyn', 'score', 900000, 999999, 999999, 'missing_tag')")" == "t"

QS=(
	"SET sift.enable_agg = on|SELECT dim_id, count(*), sum(metric) FROM facts GROUP BY dim_id ORDER BY dim_id"
	"SET sift.enable_agg = off|SELECT dim_id, count(*), sum(metric) FROM facts GROUP BY dim_id ORDER BY dim_id"
	"SET sift.enable_agg = on|SELECT dim_id, count(*), sum(metric) FROM items GROUP BY dim_id ORDER BY dim_id"
	"SET sift.enable_agg = off|SELECT dim_id, count(*), sum(metric) FROM items GROUP BY dim_id ORDER BY dim_id"
	"SELECT count(*) FROM docs WHERE body @@> '\"columnar search\"'"
	"SELECT id FROM docs WHERE body @@> 'columnar search' ORDER BY sift.score(ctid) DESC, id LIMIT 15"
	"SELECT id FROM fdocs WHERE fdocs_text(title, body) @@> 'title:field' ORDER BY sift.score(ctid) DESC, id LIMIT 10"
	"SET sift.enable_agg = on|SELECT date_trunc('day', event_date), entity_id, count(*), sum(metric) FROM event_facts GROUP BY 1, 2 ORDER BY 1, 2"
	"SET sift.enable_agg = off|SELECT date_trunc('day', event_date), entity_id, count(*), sum(metric) FROM event_facts GROUP BY 1, 2 ORDER BY 1, 2"
	"SET sift.enable_agg = on|SELECT date_trunc('month', event_date), entity_id, count(*), sum(metric) FROM event_facts GROUP BY 1, 2 ORDER BY 1, 2"
	"SELECT md5(coalesce(string_agg(concat(id, '=', metrics), ',' ORDER BY id), '')) FROM facts_dyn"
	"SET sift.enable_agg = on|SELECT metrics->>'tag', count(*) FROM facts_dyn WHERE metrics->>'tag' IN ('cat_1', 'cat_3', 'cat_7') GROUP BY 1 ORDER BY 1"
	"SET sift.enable_agg = off|SELECT metrics->>'tag', count(*) FROM facts_dyn WHERE metrics->>'tag' IN ('cat_1', 'cat_3', 'cat_7') GROUP BY 1 ORDER BY 1"
)

answers() {
	local q parts
	for q in "${QS[@]}"; do
		IFS='|' read -ra parts <<<"$q"
		sql "$1" "${parts[@]}" 2>&1 | tr '\n' ' '
		echo
	done
}

pa=$(answers "$p")
sa=$(answers "$s")
check "no query errors on standby" test "$(grep -c 'ERROR:' <<<"$sa")" == 0
check "primary and standby return bit-exact results across all 12 queries" test "$sa" == "$pa"
check "standby event_facts agg matches sift.enable_agg=off (zero ghost rows)" test "$(sql "$s" "SET sift.enable_agg = on" "SELECT count(*), sum(metric) FROM event_facts")" == "$(sql "$s" "SET sift.enable_agg = off" "SELECT count(*), sum(metric) FROM event_facts")"
check "standby facts_dyn dynamic subcolumn pruning active" test "$(sql "$s" "
DO \$\$
DECLARE p jsonb; pruned bigint;
BEGIN
	SET LOCAL enable_seqscan = off;
	EXECUTE \$q\$EXPLAIN (ANALYZE, VERBOSE, TIMING OFF, SUMMARY OFF, FORMAT JSON) SELECT count(*) FROM facts_dyn WHERE CASE WHEN jsonb_typeof(metrics->'score') = 'number' THEN (metrics->>'score')::bigint END > 19000\$q\$ INTO p;
	WITH RECURSIVE nodes(n) AS (
		SELECT p->0->'Plan'
		UNION ALL
		SELECT elem FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
	)
	SELECT COALESCE(sum(COALESCE((n->'Sift'->'Granules'->>'Pruned By Zone Map')::bigint, 0) + COALESCE((n->'Sift'->'Granules'->>'Pruned By Skip Index')::bigint, 0)), 0)
	INTO pruned FROM nodes;
	IF pruned <= 0 THEN RAISE EXCEPTION 'expected standby dynamic pruning > 0, got %', pruned; END IF;
END \$\$; SELECT 'ok';
" | tail -n 1)" == "ok"
standby_dyn_sift=$(sql "$s" "SET sift.enable_agg = on" "SELECT id, metrics->>'tag', length(metrics->>'blob') FROM facts_dyn WHERE metrics->>'tag' = 'cat_3' OR length(metrics->>'blob') > 4000 ORDER BY id")
standby_dyn_pg=$(sql "$s" "SET sift.enable_agg = off" "SET sift.enable_col_scan = off" "SELECT id, metrics->>'tag', length(metrics->>'blob') FROM facts_dyn WHERE metrics->>'tag' = 'cat_3' OR length(metrics->>'blob') > 4000 ORDER BY id")
check "standby facts_dyn 0-row differential parity vs PG SeqScan (metrics->>'tag' and >4KB blobs)" test "$standby_dyn_sift" == "$standby_dyn_pg" -a -n "$standby_dyn_sift"
check "standby facts_dyn sift.check passes with 0 errors" test "$(sql "$s" "SELECT count(*) FROM sift.check('facts_dyn', true)")" == "0"
check "standby primary-key/index checks pass on facts_col" test "$(sql "$s" "SELECT count(*) FROM sift.check('facts_col', true)")" == "0"
check "standby BM25 verify passes on docs_bm25" test "$(sql "$s" "SELECT sift.verify('docs_bm25', true) IS NOT NULL")" == "t"
check "standby multi-field BM25 wbuf verify passes on fdocs_bm25" test "$(sql "$s" "SELECT sift.verify('fdocs_bm25', true) IS NOT NULL")" == "t"
check "no 'cannot make new WAL entries' in standby log" test "$(grep -c 'cannot make new WAL entries' "$(dir "$s")/postgres.log")" == 0
check "no ERROR or PANIC in standby log" test "$(grep -cE 'ERROR:|PANIC:|TRAP:' "$(dir "$s")/postgres.log")" == 0

finish
