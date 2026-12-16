#!/usr/bin/env bash
# Six 200-row value batches (1,200 rows total, each under SIFT_L0_MICRO_MIN=256) must batch
# in the shared L0 slab rather than emitting tiny L0 parts, then publish as at most 1
# direct-L1 part with exact heap parity and clean sift.check().
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 9
node_init l0_batch 1 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off"
node_start l0_batch || bail "start failed"

out=$(sql l0_batch <<'SQL'
CREATE EXTENSION pg_sift_test CASCADE;
CREATE TABLE batch_tbl (id int NOT NULL, grp int NOT NULL, body text NOT NULL)
  USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE batch_heap (id int NOT NULL, grp int NOT NULL, body text NOT NULL);

CREATE PROCEDURE load_batches() LANGUAGE plpgsql AS $$
BEGIN
  FOR b IN 0..5 LOOP
    INSERT INTO batch_tbl
      SELECT b * 200 + i, (b * 200 + i) % 17, 'row-' || (b * 200 + i)
      FROM generate_series(1, 200) i;
    INSERT INTO batch_heap
      SELECT b * 200 + i, (b * 200 + i) % 17, 'row-' || (b * 200 + i)
      FROM generate_series(1, 200) i;
    COMMIT;
  END LOOP;
END $$;

SELECT * FROM sift._test_f2_l0_stats(true) \gset reset_
CALL load_batches();
SELECT l0_parts, l1_parts, l0_slabs FROM sift.status('batch_tbl');
SQL
) || bail "batch load failed"
IFS='|' read -r pre_l0 pre_l1 pre_slabs <<< "$out"
check "six 200-row batches emit 0 tiny L0 parts before flush ($pre_l0)" test "$pre_l0" -eq 0
check "six 200-row batches accumulate in the shared slab ($pre_slabs)" test "$pre_slabs" -eq 1

out=$(sql l0_batch "SELECT * FROM sift._test_f2_l0_stats(true)" \
  "VACUUM (FREEZE) batch_tbl" \
  "SELECT s.l0_slabs, s.l0_parts, s.l1_parts, s.l2_parts, st.direct_l1_writes FROM sift.status('batch_tbl') s, sift._test_f2_l0_stats(false) st" | tail -1) || bail "vacuum failed"
IFS='|' read -r post_slabs post_l0 post_l1 post_l2 direct_l1 <<< "$out"
check "flush emits 0 L0 parts (slabs=$post_slabs, l0=$post_l0)" test "$post_l0" -eq 0 -a "$post_slabs" -eq 0
check "flush emits <= 1 direct-L1 part (l1=$post_l1, l2=$post_l2, direct_l1=$direct_l1)" test "$post_l1" -le 1 -a "$direct_l1" -ge 1

parity=$(sql l0_batch <<'SQL'
SELECT count(*) FROM (
  (SELECT id, grp, body FROM batch_tbl EXCEPT ALL SELECT id, grp, body FROM batch_heap)
  UNION ALL
  (SELECT id, grp, body FROM batch_heap EXCEPT ALL SELECT id, grp, body FROM batch_tbl)
) diff;
SQL
) || bail "table parity failed"
check "sift_table EXCEPT ALL heap parity ($parity)" test "$parity" -eq 0

chk=$(sql l0_batch "SELECT count(*) FROM sift.check('batch_tbl'::regclass)") || bail "table check failed"
check "sift_table sift.check clean ($chk)" test "$chk" -eq 0

# Also verify four 256-row batches on a sift_col index.
out=$(sql l0_batch <<'SQL'
CREATE TABLE idx_src (id int NOT NULL, grp int NOT NULL, body text NOT NULL);
CREATE INDEX idx_col ON idx_src USING sift_col (id, grp, body) WITH (key_order = 'id');

CREATE PROCEDURE load_idx_batches() LANGUAGE plpgsql AS $$
BEGIN
  FOR b IN 0..3 LOOP
    INSERT INTO idx_src
      SELECT b * 256 + i, (b * 256 + i) % 17, 'idx-' || (b * 256 + i)
      FROM generate_series(1, 256) i;
    COMMIT;
  END LOOP;
END $$;

CALL load_idx_batches();
SELECT * FROM sift.maintain('idx_col'::regclass) \gset m_
SELECT l0_parts, l1_parts FROM sift.status('idx_col');
SQL
) || bail "index batch load failed"
IFS='|' read -r idx_l0 idx_l1 <<< "$out"
check "sift_col four 256-row batches produce 0 L0 and <= 1 L1 part (l0=$idx_l0, l1=$idx_l1)" test "$idx_l0" -eq 0 -a "$idx_l1" -le 1

idx_parity=$(sql l0_batch <<'SQL'
CREATE TEMP TABLE idx_col_rows AS
  SELECT id, grp, body FROM idx_src;
SET enable_seqscan = off;
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
SET enable_bitmapscan = off;
SELECT count(*) FROM (
  (SELECT id, grp, body FROM idx_src EXCEPT ALL SELECT id, grp, body FROM idx_col_rows)
  UNION ALL
  (SELECT id, grp, body FROM idx_col_rows EXCEPT ALL SELECT id, grp, body FROM idx_src)
) diff;
SQL
) || bail "index parity failed"
check "sift_col EXCEPT ALL heap parity ($idx_parity)" test "$idx_parity" -eq 0

idx_chk=$(sql l0_batch "SELECT count(*) FROM sift.check('idx_col'::regclass, heapallindexed => true)") || bail "index check failed"
check "sift_col sift.check clean ($idx_chk)" test "$idx_chk" -eq 0

finish
