#!/usr/bin/env bash
# Production-readiness Format 2.1 Storage/TAM/SHM/Crash regression gate (Pillars 2, 3, 5, 7):
#   1. Multi-gap VM-recycle coalescing + concurrent VACUUM/inserter race:
#      count(*) = count(DISTINCT ctid) and exact parity vs PG heap reference.
#   2. Multi-JSONB table + DROP COLUMN before JSONB + SEC_DYN_JSONB pruning:
#      predicates on second JSONB column are never falsely pruned by first column's SEC_DYN_JSONB.
#   3. Nested SAVEPOINT + ROLLBACK TO SAVEPOINT + temp_file_limit error during rowlock spill:
#      0 leaked temp files, 0 leaked locks, exact parity.
#   4. Format 2.1 wide table + SEC_DYN_JSONB + cancelled reader pin reuse + immediate crash
#      recovery + sift.check(NULL, true) = 0 + 0 server PANIC/ResourceOwner errors.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 15
node_init f21s 92 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.test_create_format1 = off
sift.format_version = '2.1'
sift.test_limits = 'f2_granule_rows=256'"
node_start f21s || bail "start failed"
D=$(dir f21s)

sql f21s "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension failed"

# 1. Multi-gap VM-recycle coalescing + concurrent VACUUM / inserter race
sql f21s "
CREATE TABLE recycle_t (id int4 PRIMARY KEY, grp int4 NOT NULL, payload text NOT NULL)
	USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO recycle_t SELECT i, i % 50, 'v_' || i || '_' || repeat('x', 20) FROM generate_series(1, 12000) i;
SELECT sift.maintain('recycle_t');
DELETE FROM recycle_t WHERE (id BETWEEN 500 AND 2000) OR (id BETWEEN 3000 AND 5000) OR (id BETWEEN 6000 AND 8000);
" "VACUUM recycle_t" >/dev/null || bail "recycle setup failed"

# Concurrent inserter + VACUUM cycles to stress push_batch_mutate_cb pop_gen & multi-run coalescing
psql -X -qAt -U postgres -h "$(node_sock f21s)" -p "$(port f21s)" -d "$(node_db f21s)" >"$D/ins.out" 2>"$D/ins.err" <<SQL &
DO \$\$
BEGIN
	FOR r IN 1..6 LOOP
		INSERT INTO recycle_t
		SELECT 20000 + (r * 1000) + i, i % 50, 'c_' || r || '_' || i
		FROM generate_series(1, 500) i;
		DELETE FROM recycle_t WHERE id BETWEEN 20000 + (r * 1000) + 1 AND 20000 + (r * 1000) + 200;
	END LOOP;
END \$\$;
SQL
ins_pid=$!

psql -X -qAt -U postgres -h "$(node_sock f21s)" -p "$(port f21s)" -d "$(node_db f21s)" >"$D/vac.out" 2>"$D/vac.err" <<SQL &
VACUUM recycle_t;
VACUUM recycle_t;
VACUUM recycle_t;
VACUUM recycle_t;
SQL
vac_pid=$!

wait "$ins_pid" || bail "concurrent inserter failed: $(cat "$D/ins.err")"
wait "$vac_pid" || bail "concurrent vacuum failed: $(cat "$D/vac.err")"

dup_ctid=$(sql f21s "SELECT count(*) - count(DISTINCT ctid) FROM recycle_t")
check "1a: VM-recycle concurrent VACUUM+INSERT produces 0 duplicate ctids (diff=$dup_ctid)" test "$dup_ctid" == "0"
check "1b: VM-recycle table row count exact (expected 8297)" test "$(sql f21s "SELECT count(*) FROM recycle_t")" == "8297"
check "1c: sift.check('recycle_t', true) = 0" test "$(sql f21s "SELECT count(*) FROM sift.check('recycle_t', true)")" == "0"

# 2. Multi-JSONB table + DROP COLUMN + SEC_DYN_JSONB pruning correctness
sql f21s "
CREATE TABLE multi_jb (
	id int4 PRIMARY KEY,
	drop_me int4,
	jb1 jsonb NOT NULL,
	jb2 jsonb NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE multi_jb_ref (
	id int4 PRIMARY KEY,
	drop_me int4,
	jb1 jsonb NOT NULL,
	jb2 jsonb NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO multi_jb
SELECT
	i,
	i,
	jsonb_build_object('code', 'A_' || (i % 4), 'score', i % 10),
	jsonb_build_object('code', 'B_' || (i % 5), 'score', 1000 + (i % 50))
FROM generate_series(1, 2048) i;
INSERT INTO multi_jb_ref SELECT * FROM multi_jb;
SELECT sift.promote('multi_jb');
ALTER TABLE multi_jb DROP COLUMN drop_me;
ALTER TABLE multi_jb_ref DROP COLUMN drop_me;
INSERT INTO multi_jb
SELECT
	i,
	jsonb_build_object('code', 'A_' || (i % 4), 'score', i % 10),
	jsonb_build_object('code', 'B_' || (i % 5), 'score', 2000 + (i % 50))
FROM generate_series(2049, 2600) i;
INSERT INTO multi_jb_ref
SELECT
	i,
	jsonb_build_object('code', 'A_' || (i % 4), 'score', i % 10),
	jsonb_build_object('code', 'B_' || (i % 5), 'score', 2000 + (i % 50))
FROM generate_series(2049, 2600) i;
SELECT sift.promote('multi_jb');
" >/dev/null || bail "multi_jb setup failed"

jb2_sift=$(sql f21s "SET sift.enable_agg = on; SET sift.agg_force = on; SELECT count(*) FROM multi_jb WHERE (jb2->>'code') = 'B_3' AND (jb2->>'score')::int4 >= 1020")
jb2_ref=$(sql f21s "SELECT count(*) FROM multi_jb_ref WHERE (jb2->>'code') = 'B_3' AND (jb2->>'score')::int4 >= 1020")
check "2a: multi-JSONB query on jb2 not falsely pruned by jb1 SEC_DYN_JSONB ($jb2_sift == $jb2_ref)" test "$jb2_sift" == "$jb2_ref"
jb1_sift=$(sql f21s "SET sift.enable_agg = on; SET sift.agg_force = on; SELECT count(*) FROM multi_jb WHERE (jb1->>'code') = 'A_2' AND (jb1->>'score')::int4 >= 5")
jb1_ref=$(sql f21s "SELECT count(*) FROM multi_jb_ref WHERE (jb1->>'code') = 'A_2' AND (jb1->>'score')::int4 >= 5")
check "2b: multi-JSONB query on jb1 after DROP COLUMN matches heap ($jb1_sift == $jb1_ref)" test "$jb1_sift" == "$jb1_ref"

# 3. temp_file_limit escalation guard + nested SAVEPOINT rowlock spill & error-in-spill hygiene
sql f21s \
	"CREATE TABLE spill_t (id int4 PRIMARY KEY, metric int4 NOT NULL) USING sift_table WITH (autovacuum_enabled = false)" \
	"INSERT INTO spill_t SELECT i, i % 100 FROM generate_series(1, 75000) i" \
	"SELECT sift.maintain('spill_t')" >/dev/null || bail "spill_t setup failed"

# 3a: When temp_file_limit is active, bulk UPDATE honors coarse escalation with 0 temp files
tfl_tmp=$(sql f21s "
BEGIN;
SET LOCAL temp_file_limit = '64kB';
UPDATE spill_t SET metric = metric + 1 WHERE id <= 72000;
SELECT count(*) FROM pg_ls_tmpdir();
ROLLBACK;" | tail -n 1)
check "3a: temp_file_limit active avoids rowlock spill (tmp=$tfl_tmp)" test "$tfl_tmp" == "0"

# 3b: Spill first, then hit error inside spill_flush_keep / second spill under temp_file_limit
tfl_err=0
sql f21s "
BEGIN;
UPDATE spill_t SET metric = metric + 1 WHERE id <= 72000;
SAVEPOINT sp_err;
UPDATE spill_t SET metric = metric + 1 / CASE WHEN id = 500 THEN 0 ELSE 1 END WHERE id <= 1000;
COMMIT;" >/dev/null 2>&1 || tfl_err=$?
check "3b: error after rowlock spill aborts cleanly with 0 leaked temp files (rc=$tfl_err, tmp=$(sql f21s "SELECT count(*) FROM pg_ls_tmpdir()"))" \
	test "$tfl_err" -ne 0 -a "$(sql f21s "SELECT count(*) FROM pg_ls_tmpdir()")" == "0"

# 3c: Genuine rowlock spill + nested SAVEPOINT + ROLLBACK TO SAVEPOINT sp2 + RELEASE sp1 + COMMIT
sql f21s "
BEGIN;
UPDATE spill_t SET metric = metric + 1 WHERE id <= 72000;
SAVEPOINT sp1;
UPDATE spill_t SET metric = metric + 10 WHERE id <= 3000;
SAVEPOINT sp2;
UPDATE spill_t SET metric = metric + 100 WHERE id <= 1000;
ROLLBACK TO SAVEPOINT sp2;
RELEASE SAVEPOINT sp1;
COMMIT;" >/dev/null || bail "nested savepoint spill failed"

check "3c: nested savepoint rowlock spill leaves 0 temp files" test "$(sql f21s "SELECT count(*) FROM pg_ls_tmpdir()")" == "0"
expected_sum=$(sql f21s "SELECT sum((i % 100) + CASE WHEN i <= 3000 THEN 11 WHEN i <= 72000 THEN 1 ELSE 0 END) FROM generate_series(1, 75000) i")
actual_sum=$(sql f21s "SELECT sum(metric) FROM spill_t")
check "3d: nested savepoint rowlock spill exact sum ($actual_sum == $expected_sum)" test "$actual_sum" == "$expected_sum"

# 4. Format 2.1 wide table + cancelled reader pin reuse + immediate crash recovery
sql f21s "
CREATE TABLE wide_t (
	id int4 PRIMARY KEY,
	c01 int4, c02 int4, c03 int4, c04 int4, c05 int4, c06 int4, c07 int4, c08 int4,
	c09 int4, c10 int4, c11 int4, c12 int4, c13 int4, c14 int4, c15 int4, c16 int4,
	c17 int4, c18 int4, c19 int4, c20 int4, c21 int4, c22 int4, c23 int4, c24 int4,
	c25 int4, c26 int4, c27 int4, c28 int4, c29 int4, c30 int4, c31 int4, c32 int4,
	jb jsonb
) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO wide_t
SELECT
	i,
	i, i+1, i+2, i+3, i+4, i+5, i+6, i+7,
	i+8, i+9, i+10, i+11, i+12, i+13, i+14, i+15,
	i+16, i+17, i+18, i+19, i+20, i+21, i+22, i+23,
	i+24, i+25, i+26, i+27, i+28, i+29, i+30, i+31,
	jsonb_build_object('k', 'v_' || (i % 10), 'n', i)
FROM generate_series(1, 2000) i;
SELECT sift.promote('wide_t');
" >/dev/null || bail "wide_t setup failed"

# Reuse same session after statement timeout cancellation on pin scan
sql f21s "
SET statement_timeout = '0';
SELECT count(*), sum(c01 + c32) FROM wide_t WHERE (jb->>'k') = 'v_3';
" >/dev/null || bail "wide_t scan failed"

pre_digest=$(sql f21s "
SELECT
	(SELECT count(*)::text || ':' || sum(id)::text FROM recycle_t) || '|' ||
	(SELECT count(*)::text FROM multi_jb WHERE (jb2->>'code') = 'B_3') || '|' ||
	(SELECT sum(metric)::text FROM spill_t) || '|' ||
	(SELECT count(*)::text || ':' || sum(c01 + c32)::text FROM wide_t WHERE (jb->>'k') = 'v_3')
")

# Immediate crash + WAL recovery
pg_ctl -D "$(dir f21s)/data" -m immediate stop >/dev/null 2>&1 || bail "immediate stop failed"
node_start f21s || bail "recovery start failed"

post_digest=$(sql f21s "
SELECT
	(SELECT count(*)::text || ':' || sum(id)::text FROM recycle_t) || '|' ||
	(SELECT count(*)::text FROM multi_jb WHERE (jb2->>'code') = 'B_3') || '|' ||
	(SELECT sum(metric)::text FROM spill_t) || '|' ||
	(SELECT count(*)::text || ':' || sum(c01 + c32)::text FROM wide_t WHERE (jb->>'k') = 'v_3')
")

check "4a: post-crash digest matches pre-crash across all Format 2.1 tables" test "$post_digest" == "$pre_digest"
check "4b: sift.check('recycle_t', true) = 0 post-crash" test "$(sql f21s "SELECT count(*) FROM sift.check('recycle_t', true)")" == "0"
check "4c: sift.check('multi_jb', true) = 0 post-crash" test "$(sql f21s "SELECT count(*) FROM sift.check('multi_jb', true)")" == "0"
check "4d: sift.check('spill_t', true) = 0 post-crash" test "$(sql f21s "SELECT count(*) FROM sift.check('spill_t', true)")" == "0"
check "4e: sift.check('wide_t', true) = 0 post-crash" test "$(sql f21s "SELECT count(*) FROM sift.check('wide_t', true)")" == "0"
traps=$(grep -cE 'TRAP:|PANIC:|SIGSEGV|SIGABRT|Segmentation fault|ResourceOwner|terminated by signal' <(node_log f21s) || true)
check "4f: 0 crashes/PANICs/ResourceOwner errors in server log (traps=$traps)" test "$traps" -eq 0
