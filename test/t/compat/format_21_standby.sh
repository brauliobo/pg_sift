#!/usr/bin/env bash
# Format 2.1 streaming hot-standby replication & WAL replay parity:
# exercises Format 2.0 -> 2.1 in-place upgrade, log-structured manifest, custom-RMGR L0/pend_del,
# sift_table vblock recycle, Format 1.10 64-bit BM25 + inline wbuf positions, and inline SIFT_PROJ_AGG
# (INSERT, UPDATE, DELETE, ROLLBACK) on primary, catches up hot standby, and asserts zero WAL errors
# and bit-exact query parity between primary and standby.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"
plan 13

p=f21_primary
s=f21_standby
node_init "$p" 92 "wal_level = replica
max_wal_senders = 4
autovacuum = off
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
# 6. Inline SIFT_PROJ_AGG (INSERT, UPDATE, DELETE, rolled-back INSERT)
sql "$p" \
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
	"CREATE TABLE event_facts (id int, entity_id int, event_date timestamp, metric bigint) USING sift_table WITH (autovacuum_enabled = false)" \
	"SELECT sift.create_projection('event_facts', 'daily_metrics', 'GROUP BY date_trunc(''day'', event_date), entity_id MEASURES count(*), sum(metric)')" \
	"INSERT INTO event_facts SELECT g, g % 10, timestamp '2026-01-01 00:00:00' + ((g % 20) * interval '1 day') + ((g % 12) * interval '1 hour'), g % 100 FROM generate_series(1, 3000) g" \
	"UPDATE event_facts SET metric = metric + 10 WHERE id % 20 = 0" \
	"DELETE FROM event_facts WHERE id % 25 = 0" \
	"BEGIN; INSERT INTO event_facts SELECT 9000 + g, g % 10, timestamp '2026-01-05 12:00:00', 500 FROM generate_series(1, 100) g; ROLLBACK;" >/dev/null || bail "Format 2.1 primary writes failed"

check "standby catches up after all 6 Format 2.1 WAL operations" catchup "$p" "$s"

check "standby sees facts_col at 2.1 with mixed 2.0 + 2.1 parts" test "$(sql "$s" "SELECT (SELECT major || '.' || minor FROM sift.index_format('facts_col')) = '2.1' AND (SELECT count(*) FILTER (WHERE hdr_version = 1) > 0 AND count(*) FILTER (WHERE hdr_version = 2) > 0 FROM sift._test_f2_part_versions('facts_col'))")" == "t"
check "standby sees items at 2.1" test "$(sql "$s" "SELECT major || '.' || minor FROM sift.index_format('items')")" == "2.1"
check "standby sees docs_bm25 with mixed 1.9 + 1.10 segments" test "$(sql "$s" "SELECT (count(*) FILTER (WHERE format <= 9) > 0 AND count(*) FILTER (WHERE format = 10) > 0) FROM sift._test_segment_formats('docs_bm25') WHERE kind = 'immutable'")" == "t"
check "standby sees inline SIFT_PROJ_AGG daily_metrics populated" test "$(sql "$s" "SELECT rows > 0 FROM sift.secondary_projections WHERE name = 'daily_metrics'")" == "t"

QS=(
	"SET sift.enable_agg = on|SELECT dim_id, count(*), sum(metric) FROM facts GROUP BY dim_id ORDER BY dim_id"
	"SET sift.enable_agg = off|SELECT dim_id, count(*), sum(metric) FROM facts GROUP BY dim_id ORDER BY dim_id"
	"SET sift.enable_agg = on|SELECT dim_id, count(*), sum(metric) FROM items GROUP BY dim_id ORDER BY dim_id"
	"SET sift.enable_agg = off|SELECT dim_id, count(*), sum(metric) FROM items GROUP BY dim_id ORDER BY dim_id"
	"SELECT count(*) FROM docs WHERE body @@> '\"columnar search\"'"
	"SELECT id FROM docs WHERE body @@> 'columnar search' ORDER BY sift.score(ctid) DESC, id LIMIT 15"
	"SET sift.enable_agg = on|SELECT date_trunc('day', event_date), entity_id, count(*), sum(metric) FROM event_facts GROUP BY 1, 2 ORDER BY 1, 2"
	"SET sift.enable_agg = off|SELECT date_trunc('day', event_date), entity_id, count(*), sum(metric) FROM event_facts GROUP BY 1, 2 ORDER BY 1, 2"
	"SET sift.enable_agg = on|SELECT date_trunc('month', event_date), entity_id, count(*), sum(metric) FROM event_facts GROUP BY 1, 2 ORDER BY 1, 2"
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
check "primary and standby return bit-exact results across all 9 queries" test "$sa" == "$pa"
check "standby event_facts agg matches sift.enable_agg=off (zero ghost rows)" test "$(sql "$s" "SET sift.enable_agg = on" "SELECT count(*), sum(metric) FROM event_facts")" == "$(sql "$s" "SET sift.enable_agg = off" "SELECT count(*), sum(metric) FROM event_facts")"
check "standby primary-key/index checks pass on facts_col" test "$(sql "$s" "SELECT count(*) FROM sift.check('facts_col', true)")" == "0"
check "standby BM25 verify passes on docs_bm25" test "$(sql "$s" "SELECT sift.verify('docs_bm25', true) IS NOT NULL")" == "t"
check "no 'cannot make new WAL entries' in standby log" test "$(grep -c 'cannot make new WAL entries' "$(dir "$s")/postgres.log")" == 0
check "no ERROR or PANIC in standby log" test "$(grep -cE 'ERROR:|PANIC:|TRAP:' "$(dir "$s")/postgres.log")" == 0

finish
