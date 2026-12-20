#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP requires Format 2 testing'; exit 0; fi

plan 12
node_init f24p 0 "autovacuum = off"
node_start f24p || bail "start failed"

sql f24p <<'SQL' || bail "fixture failed"
CREATE EXTENSION pg_sift_test CASCADE;

CREATE FUNCTION section_known(int4) RETURNS bool
AS 'pg_sift', 'sift_test_f23_section_known' LANGUAGE C STRICT;

CREATE TABLE items (
	id int PRIMARY KEY,
	grp int NOT NULL,
	cat int NOT NULL,
	val int NOT NULL,
	label text NOT NULL
);

INSERT INTO items
SELECT
	i,
	CASE WHEN i <= 2000 THEN 1 ELSE 10 + (i % 200) END,
	i % 8,
	(i * 17) % 1000,
	CASE WHEN i <= 1500 THEN 'common' ELSE 'item-' || (i % 100) END
FROM generate_series(1, 4000) i;

-- Build Format 2.0, 2.1, 2.2, 2.3, and 2.4 indexes on the same table
SET sift.format_version = '2.0';
CREATE INDEX items_f20 ON items USING sift_col (id, grp, cat, val, label) WITH (key_order = 'grp, id');
SET sift.format_version = '2.1';
CREATE INDEX items_f21 ON items USING sift_col (id, grp, cat, val, label) WITH (key_order = 'grp, id');
SET sift.format_version = '2.2';
CREATE INDEX items_f22 ON items USING sift_col (id, grp, cat, val, label) WITH (key_order = 'grp, id');
SET sift.format_version = '2.3';
CREATE INDEX items_f23 ON items USING sift_col (id, grp, cat, val, label) WITH (key_order = 'grp, id');
SET sift.format_version = '2.4';
CREATE INDEX items_f24 ON items USING sift_col (id, grp, cat, val, label) WITH (key_order = 'grp, id');
RESET sift.format_version;

-- Tiny table (< 64 rows) under Format 2.4: optional SEC_MERGEABLE_STATS omitted gracefully
CREATE TABLE tiny_items (id int PRIMARY KEY, grp int NOT NULL, val int NOT NULL);
INSERT INTO tiny_items SELECT i, i % 4, i * 10 FROM generate_series(1, 32) i;
SET sift.format_version = '2.4';
CREATE INDEX tiny_items_f24 ON tiny_items USING sift_col (id, grp, val);
RESET sift.format_version;

VACUUM (FREEZE, ANALYZE) items, tiny_items;
SQL

# 1. Section tag SEC_MERGEABLE_STATS (0x021C) is registered
check "SEC_MERGEABLE_STATS tag 0x021C is known" test "$(sql f24p "SELECT section_known(x'021C'::int4)")" = "t"

# 2. Format versions preserved across 2.0..2.4
fmts=$(sql f24p "SELECT r::text || '=' || f.major || '.' || f.minor
	FROM unnest(ARRAY['items_f20','items_f21','items_f22','items_f23','items_f24']::regclass[]) r,
	LATERAL sift.index_format(r) f ORDER BY 1" | tr '\n' ' ')
diag "fmts=$fmts"
check "all format minors 2.0..2.4 preserved" test "$fmts" = "items_f20=2.0 items_f21=2.1 items_f22=2.2 items_f23=2.3 items_f24=2.4 "

# 3. Format 2.4 index has bit 50 (SIFT_F24_MERGEABLE_STATS) accepted & stamped; legacy 2.0..2.3 pass sift.check
check "items_f24 passes sift.check" test "$(sql f24p "SELECT count(*) FROM sift.check('items_f24', true)")" = "0"
check "legacy 2.0..2.3 indexes pass sift.check" test "$(sql f24p "SELECT sum(c) FROM (
	SELECT count(*) c FROM sift.check('items_f20', true)
	UNION ALL SELECT count(*) FROM sift.check('items_f21', true)
	UNION ALL SELECT count(*) FROM sift.check('items_f22', true)
	UNION ALL SELECT count(*) FROM sift.check('items_f23', true)) t")" = "0"

# 4. Capability bit 50 accepted on upgrade, and combined with bits 37 & 47
check "bit 50 accepted by upgrade" test "$(sql f24p "SELECT sift._test_f2_upgrade_format('items_f23', 4, (1::int8 << 50))")" != ""
check "combined bits 37|47|50 accepted" test "$(sql f24p "SELECT sift._test_f2_upgrade_format('items_f24', 4, (1::int8 << 37) | (1::int8 << 47) | (1::int8 << 50))")" != ""

# 5. An unallocated bit is rejected cleanly, alone and next to an allocated one
bad=$(sql f24p "SELECT sift._test_f2_upgrade_format('items_f24', 4, sift._test_f2_unallocated_compat_bit())" 2>&1 || true)
mixed=$(sql f24p "SELECT sift._test_f2_upgrade_format('items_f24', 4, (1::int8 << 50) | sift._test_f2_unallocated_compat_bit())" 2>&1 || true)
check "unallocated bit rejected" bash -c "grep -qi 'unknown format capability' <<<\"\$1\"" _ "$bad"
check "unallocated bit next to bit 50 rejected" bash -c "grep -qi 'unknown format capability' <<<\"\$1\"" _ "$mixed"

# 6. Optional stats absence on tiny Format 2.4 index gracefully falls back
check "tiny Format 2.4 index passes sift.check" test "$(sql f24p "SELECT count(*) FROM sift.check('tiny_items_f24', true)")" = "0"
tiny_sum=$(sql f24p "SELECT sum(val) FROM tiny_items WHERE grp = 1")
check "tiny Format 2.4 index query parity" test "$tiny_sum" = "1200"

# 7. Mixed 2.3 + 2.4 parts after in-place upgrade of items_f23 + append + compaction
sql f24p <<'SQL' || bail "mixed upgrade failed"
INSERT INTO items
SELECT 4000 + i, 500 + (i % 50), i % 8, i * 3, 'mixed-' || i
FROM generate_series(1, 500) i;
SELECT sift.promote('items_f23');
SELECT sift.merge('items_f23', true);
SQL

check "upgraded mixed 2.3->2.4 index passes sift.check" test "$(sql f24p "SELECT count(*) FROM sift.check('items_f23', true)")" = "0"

idx_agg=$(sql f24p "SET enable_seqscan = off; SELECT count(*), sum(val) FROM items WHERE grp = 1")
heap_agg=$(sql f24p "SET enable_indexscan = off; SET enable_bitmapscan = off; SET sift.enable_agg = off; SELECT count(*), sum(val) FROM items WHERE grp = 1")
check "mixed 2.3->2.4 query parity vs heap" test "$idx_agg" = "$heap_agg"

node_stop f24p
