#!/usr/bin/env bash
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

# Component-local size-balanced compaction: an L1 component overlapping a large L2 part stays at L1
# without rewriting the L2 part, while disjoint L1 components promote independently to L2, keeping
# committed write amplification <= 2.25x.
plan 6
p=compwa
node_init "$p" 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = off
max_parallel_maintenance_workers = 0
max_parallel_workers_per_gather = 0"
node_start "$p" || bail "start failed"

sql "$p" 'CREATE EXTENSION pg_sift_test CASCADE' \
	'CREATE TABLE records (k bigint NOT NULL, body text NOT NULL)' \
	"INSERT INTO records SELECT i, md5(i::text) FROM generate_series(1, 12288) i" \
	"CREATE INDEX records_col ON records USING sift_col (k, body) WITH (key_order = 'k', preagg = 'off')" >/dev/null || bail "setup failed"

orig=$(sql "$p" "SELECT part_gen FROM sift._test_f2_parts('records_col', 1, NULL) WHERE level = 2")
orig_bytes=$(sql "$p" "SELECT bytes FROM sift.parts('records_col') WHERE part_gen = $orig")
[[ -n $orig && -n $orig_bytes ]] || bail "missing initial L2 part"

# Build 4 L1 parts: b=0 overlaps the large L2 part [1..12288], while b=1..3 form a disjoint component [20001..20900].
sql "$p" "DO \$\$
BEGIN
 FOR b IN 0..3 LOOP
  FOR c IN 1..2 LOOP
   INSERT INTO records SELECT i + least(b, 1) * 20000, md5((b * 100000 + c * 10000 + i)::text)
   FROM generate_series(1, CASE WHEN b = 0 THEN 128 ELSE 900 END) i;
   COMMIT;
   PERFORM sift._test_f2_slab_flush('records_col', 1, NULL);
   COMMIT;
  END LOOP;
  PERFORM sift._test_f2_compact('records_col', 1, NULL, array_agg(part_gen))
  FROM sift._test_f2_parts('records_col', 1, NULL) WHERE level = 0;
  COMMIT;
 END LOOP;
END \$\$" >/dev/null || bail "ingest failed"

l1_before=$(sql "$p" "SELECT count(*), coalesce(sum(bytes), 0) FROM sift.parts('records_col') WHERE level = 1")
IFS='|' read -r l1_cnt l1_bytes <<<"$l1_before"
check "four L1 parts staged before compaction" test "$l1_cnt" -eq 4

wal_before=$(sql "$p" "SELECT pg_current_wal_insert_lsn()")
step=$(sql "$p" "SELECT sift._test_f2_compact_step('records_col', 1, 2)")
wal_bytes=$(sql "$p" "SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(), '$wal_before')")
check "background compaction step completes ($step)" test "$step" = done -o "$step" = more

after=$(sql "$p" "SELECT count(*) FILTER (WHERE level = 2), count(*) FILTER (WHERE level = 1),
	bool_or(part_gen = $orig AND level = 2),
	coalesce(sum(bytes) FILTER (WHERE level = 2 AND part_gen <> $orig), 0)
	FROM sift.parts('records_col')")
IFS='|' read -r l2_cnt l1_after orig_kept new_l2_bytes <<<"$after"
check "original large L2 part is untouched and disjoint component promoted independently (l2=$l2_cnt l1=$l1_after kept=$orig_kept)" \
	test "$l2_cnt|$l1_after|$orig_kept" = "2|1|t"

# Committed output bytes of the compaction must stay <= 2.25x the staged L1 bytes (never rewriting the large L2 part).
wa_ok=$(sql "$p" "SELECT ($new_l2_bytes::numeric / greatest($l1_bytes, 1)) <= 2.25 AND $new_l2_bytes < $orig_bytes")
diag "staged_l1=$l1_bytes new_l2=$new_l2_bytes orig_l2=$orig_bytes wal=$wal_bytes"
check "committed compaction WA <= 2.25x" test "$wa_ok" = t

rows=$(sql "$p" "SET sift.agg_force = on" "SELECT count(*) = 17944 AND count(*) FILTER (WHERE k > 20000) = 5400 FROM records" | tail -1)
check "all rows visible after component-local promotion" test "$rows" = t

chk=$(sql "$p" "SELECT count(*) FROM sift.check('records_col', true)")
check "sift.check finds no problems" test "$chk" = 0
finish
