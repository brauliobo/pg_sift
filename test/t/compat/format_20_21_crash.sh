#!/usr/bin/env bash
# Format 2.0 -> 2.1 cross-version restart & crash-recovery compatibility:
# creates Format 2.0 relations (sift_col, sift_table, BM25), restarts under default 2.1,
# verifies 2.0 auto-preservation, upgrades in place, writes mixed 2.0 + 2.1 parts,
# crashes immediately, and verifies WAL recovery preserves mixed parts and exact query results.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

node_init f21c 91 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.test_create_format1 = off
sift.format_version = '2.0'"
node_start f21c || bail "start failed"

sql f21c "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"
sql f21c "
CREATE TABLE facts (id int PRIMARY KEY, entity_id int NOT NULL, dim_id int NOT NULL, metric int NOT NULL, label text NOT NULL);
INSERT INTO facts SELECT i, 1 + (i % 30), i % 6, (i * 11) % 400, 'l' || (i % 15) FROM generate_series(1, 2500) i;
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, dim_id, metric, label) WITH (key_order = 'entity_id');
CREATE TABLE items (id int PRIMARY KEY, dim_id int NOT NULL, metric int NOT NULL) USING sift_table;
INSERT INTO items SELECT i, i % 6, (i * 5) % 250 FROM generate_series(1, 1500) i;
SELECT sift.promote('items');
CREATE TABLE docs (id int PRIMARY KEY, body text NOT NULL);
INSERT INTO docs SELECT i, 'columnar search engine doc' || (i % 20) FROM generate_series(1, 200) i;
CREATE INDEX docs_bm25 ON docs USING sift (body);
" >/dev/null || bail "2.0 fixture setup failed"

digest_sql="SELECT (SELECT count(*)::text || ':' || sum(metric)::text FROM facts) || '|' || (SELECT count(*)::text || ':' || sum(metric)::text FROM items) || '|' || (SELECT count(*)::text FROM docs WHERE body @@> 'columnar search')"
d0=$(sql f21c "$digest_sql")

# Restart under default sift.format_version = '2.1'
sed -i.bak "/sift\.format_version/d" "$(dir f21c)/data/postgresql.conf"
rm -f "$(dir f21c)/data/postgresql.conf.bak"
node_stop f21c || bail "stop failed"
node_start f21c || bail "restart under 2.1 failed"

plan 10
check "server defaults to sift.format_version = 2.1" test "$(sql f21c "SHOW sift.format_version")" == "2.1"
check "2.0 sift_col reopens at 2.0" test "$(sql f21c "SELECT major || '.' || minor FROM sift.index_format('facts_col')")" == "2.0"
check "2.0 sift_table reopens at 2.0" test "$(sql f21c "SELECT major || '.' || minor FROM sift.index_format('items')")" == "2.0"
check "digests match after restart under 2.1" test "$(sql f21c "$digest_sql")" == "$d0"

# Upgrade in place to 2.1 and add new 2.1 parts alongside existing 2.0 parts (separate transactions so INSERT commits before promote)
sql f21c \
	"SELECT sift._test_f2_upgrade_format('facts_col', 1, 0)" \
	"SELECT sift._test_f2_upgrade_format('items', 1, 0)" \
	"INSERT INTO facts SELECT i, 1 + (i % 30), i % 6, (i * 11) % 400, 'l' || (i % 15) FROM generate_series(2501, 3200) i" \
	"SELECT sift.promote('facts_col')" \
	"INSERT INTO items SELECT i, i % 6, (i * 5) % 250 FROM generate_series(1501, 2200) i" >/dev/null || bail "upgrade + mixed write failed"

d1=$(sql f21c "$digest_sql")
check "facts_col holds mixed 2.0 + 2.1 parts before crash" test "$(sql f21c "SELECT (count(*) FILTER (WHERE hdr_version = 1) > 0 AND count(*) FILTER (WHERE hdr_version = 2) > 0) FROM sift._test_f2_part_versions('facts_col')")" == "t"
check "items holds mixed 2.0 + 2.1 parts before crash" test "$(sql f21c "SELECT (count(*) FILTER (WHERE hdr_version = 1) > 0 AND count(*) FILTER (WHERE hdr_version = 2) > 0) FROM sift._test_f2_part_versions('items')")" == "t"

# Crash immediately and verify WAL recovery preserves format 2.1 + mixed parts + query answers
pg_ctl -D "$(dir f21c)/data" -m immediate stop >/dev/null 2>&1 || bail "immediate stop failed"
node_start f21c || bail "recovery start failed"

check "facts_col stays 2.1 after crash recovery" test "$(sql f21c "SELECT major || '.' || minor FROM sift.index_format('facts_col')")" == "2.1"
check "facts_col keeps mixed 2.0 + 2.1 parts after crash recovery" test "$(sql f21c "SELECT (count(*) FILTER (WHERE hdr_version = 1) > 0 AND count(*) FILTER (WHERE hdr_version = 2) > 0) FROM sift._test_f2_part_versions('facts_col')")" == "t"
check "digests match after crash recovery" test "$(sql f21c "$digest_sql")" == "$d1"
check "sift.check passes with 0 errors after crash recovery" test "$(sql f21c "SELECT count(*) FROM sift.check(NULL, true)")" == "0"

finish
