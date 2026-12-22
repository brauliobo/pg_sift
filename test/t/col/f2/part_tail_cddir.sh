#!/usr/bin/env bash
# C3: Mutable SIFT_PT_PART_TAIL (0x90) + appendable SIFT_PT_COL_DELTA_DIR (0xA0)
# across preloaded custom RMGR and non-preloaded GenericXLog, crash recovery,
# streaming standby replay, and paired snapshot consistency.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test' >&2; exit 0; }

plan 39

plan_l0_after_tail_creation() {
	local p=$1 reader warm cold before old after new blocks
	local reader_log="$(dir "$p")/plan-l0.out"

	sql "$p" <<'SQL' >/dev/null || bail "plan L0 fixture"
CREATE FUNCTION pt_plan_l0(regclass, bigint) RETURNS text
AS 'pg_sift', 'sift_test_f2_l0_plan_probe' LANGUAGE C STRICT;
CREATE TABLE pt_plan_rows (id bigint PRIMARY KEY, v int)
WITH (autovacuum_enabled = false);
INSERT INTO pt_plan_rows SELECT i, i FROM generate_series(1, 100) i;
CREATE INDEX pt_plan_idx ON pt_plan_rows USING sift_col (id, v)
WITH (key_order = 'id', track_changes = 'id');
VACUUM (FREEZE) pt_plan_rows;
SELECT sift._test_f2_split('pt_plan_idx', 1, NULL, 200);
DELETE FROM pt_plan_rows WHERE id = 1;
SQL
	check "plan L0 starts with two partitions and one delete-only tail" test \
		"$(sql "$p" "SELECT count(*), count(*) FILTER (WHERE has_pending), count(*) FILTER (WHERE has_slab)
			FROM sift._test_f2_partitions('pt_plan_idx')")" = '2|1|0'
	tap_tx_hold "$p" plan_l0 "SELECT pg_advisory_lock(7801)"
	sql "$p" "SELECT pt_plan_l0('pt_plan_idx', 7801)" >"$reader_log" 2>&1 &
	reader=$!
	tap_tx_wait_blocked "$p" || bail "plan L0 reader gate: $(cat "$reader_log")"
	sql "$p" "INSERT INTO pt_plan_rows VALUES (201, 201)" >/dev/null || bail "create the second partition tail"
	cold=$(sql "$p" "SELECT pt_plan_l0('pt_plan_idx', 0)") || bail "cold plan L0 reader"
	tap_tx_release plan_l0
	wait "$reader" || bail "warm plan L0 reader: $(cat "$reader_log")"
	warm=$(cat "$reader_log")
	IFS='|' read -r before old after new blocks <<<"$warm"
	check "second partition has its first slab" test \
		"$(sql "$p" "SELECT has_slab FROM sift._test_f2_partitions('pt_plan_idx') WHERE key_lo = 200")" = t
	check "warm plan finds L0 and advances the pinned manifest ($warm)" \
		test "$before|$after" = '0|1' -a "$new" -gt "$old"
	check "warm and cold plans agree on L0 and manifest ($cold)" test "${cold%|*}" = "1|$new|1|$new"
	check "unchanged warm L0 probe reads only metapage Block 0 ($blocks)" test "$blocks" -le 1
}

run_lane() {
	local lane=$1 preload='' p=pt_p$1 s=pt_s$1
	[[ $lane == 0 ]] || preload=pg_sift

	node_init "$p" "$((lane * 2 + 1))" "wal_level = replica
max_wal_senders = 4
autovacuum = off
shared_preload_libraries = '$preload'
sift.async_maintenance = off
sift.test_create_format1 = off"
	node_start "$p" || bail "start primary $lane"

	sql "$p" <<'SQL' >/dev/null || bail "setup $lane"
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_walinspect;
CREATE FUNCTION meta_compat(rel regclass) RETURNS int8
AS 'pg_sift', 'sift_test_meta_compat_flags' LANGUAGE C STRICT;
CREATE PROCEDURE pt_churn(from_id int, to_id int) LANGUAGE plpgsql AS $$
BEGIN
	FOR i IN from_id..to_id LOOP
		UPDATE pt_rows SET payload = repeat('b', 432) WHERE id = i;
		COMMIT;
	END LOOP;
END $$;

CREATE TABLE pt_rows (id int PRIMARY KEY, v int NOT NULL, payload text NOT NULL)
WITH (fillfactor = 50, autovacuum_enabled = false);
INSERT INTO pt_rows
SELECT i, i % 100, 'a' || (SELECT string_agg(encode(sha512((i * 20 + j)::text::bytea), 'base64'), '') FROM generate_series(1, 18) j)
FROM generate_series(1, 20000) i;
CREATE INDEX pt_idx ON pt_rows USING sift_col (id, v, payload)
WITH (key_order = 'id', track_changes = 'id');
VACUUM (FREEZE, ANALYZE) pt_rows;

CREATE TABLE pt_base AS
SELECT coalesce((SELECT sum(nblocks) FROM sift.col_extents('pt_idx') WHERE what IN ('partdir', 'partlist')), 0) AS list_blocks,
       coalesce((SELECT max(part_gen) FROM sift.parts('pt_idx')), 0) AS max_gen;
SQL

	check "lane $lane sets SIFT_COMPAT_PART_TAIL (bit 15 = 0x8000)" \
		test "$(sql "$p" "SELECT (meta_compat('pt_idx') & 32768) = 32768")" = t

	node_clone "$p" "$s" "$((lane * 2 + 2))" "hot_standby_feedback = on"
	node_start "$s" || bail "start standby $lane"
	catchup "$p" "$s" || bail "baseline catchup $lane"

	# Seed initial PartTail + push > 260 col_delta pages to trigger indexed CDDIR,
	# in-place CDDIR appends (0xA0), and at least one CDDIR overflow page, alongside L0/pend_del rollovers.
	sql "$p" "CALL pt_churn(1, 1);" >/dev/null || bail "initial churn $lane"
	local lsn0
	lsn0=$(sql "$p" "SELECT pg_current_wal_insert_lsn()")

	sql "$p" <<'SQL' >/dev/null || bail "overflow churn $lane"
CALL pt_churn(2, 4300);
INSERT INTO pt_rows SELECT 20000 + g, g % 100, repeat('c', 32) FROM generate_series(1, 20) g;
DELETE FROM pt_rows WHERE id BETWEEN 5001 AND 5030;
SQL

	local res
	res=$(sql "$p" "
		SELECT ((SELECT sum(nblocks) FROM sift.col_extents('pt_idx') WHERE what IN ('partdir', 'partlist')) <= b.list_blocks + 2)::text || '|' ||
		       ((SELECT max(part_gen) FROM sift.parts('pt_idx')) = b.max_gen)::text || '|' ||
		       ((SELECT coalesce(sum(nblocks), 0) FROM sift.col_extents('pt_idx') WHERE what = 'part_tail') = 1)::text || '|' ||
		       ((SELECT coalesce(sum(nblocks), 0) FROM sift.col_extents('pt_idx') WHERE what = 'col_delta') >= 260)::text
		FROM pt_base b")
	check "lane $lane in-place PartTail + multi-page CDDIR keep partdir/partlist O(1) ($res)" \
		test "$res" = "true|true|true|true"

	check "lane $lane scan snapshot owns the CDDIR entries" test \
		"$(sql "$p" "SELECT sift._test_f2_scan_owns_cddir('pt_idx')")" = t

	if [[ $lane == 1 ]]; then
		local recs
		recs=$(sql "$p" "SELECT count(DISTINCT record_type) FROM pg_get_wal_records_info('$lsn0', pg_current_wal_flush_lsn()) WHERE resource_manager = 'pg_sift_table_vm' AND record_type IN ('PART_TAIL_SET', 'CDDIR_APPEND')")
		check "lane $lane emits both PART_TAIL_SET (0x90) and CDDIR_APPEND (0xA0)" test "$recs" = 2
	else
		local custom_recs
		custom_recs=$(sql "$p" "SELECT count(*) FROM pg_get_wal_records_info('$lsn0', pg_current_wal_flush_lsn()) WHERE resource_manager = 'pg_sift_table_vm' AND record_type IN ('PART_TAIL_SET', 'CDDIR_APPEND')")
		check "lane $lane without preload uses GenericXLog fallback (0 custom records)" test "$custom_recs" = 0
	fi

	check "lane $lane standby catches up over PART_TAIL_SET + CDDIR_APPEND" catchup "$p" "$s"
	check "lane $lane standby scan snapshot owns the CDDIR entries" test \
		"$(sql "$s" "SELECT sift._test_f2_scan_owns_cddir('pt_idx')")" = t

	check "lane $lane standby parity matches primary" test \
		"$(sql "$s" "SET enable_seqscan = off; SELECT count(*), sum(v), sum(length(payload)) FROM pt_rows")" = \
		"$(sql "$p" "SET enable_seqscan = on; SET enable_bitmapscan = off; SELECT count(*), sum(v), sum(length(payload)) FROM pt_rows")"

	# Crash recovery + clean check + structural drain after VACUUM + standby catchup.
	sql "$p" "DELETE FROM pt_rows WHERE id BETWEEN 6001 AND 6700;" >/dev/null || bail "delete $lane"
	crash "$p"
	node_start "$p" || bail "restart after crash $lane"
	check "lane $lane passes sift.check after crash recovery" test "$(sql "$p" "SELECT count(*) FROM sift.check('pt_idx', true)")" = 0
	catchup "$p" "$s" || bail "post-crash catchup $lane"
	sql "$p" "VACUUM pt_rows;" >/dev/null || bail "vacuum $lane"
	catchup "$p" "$s" || bail "post-vacuum catchup $lane"
	sql "$p" "SELECT sift._test_f2_reclaim('pt_idx');" >/dev/null || bail "reclaim $lane"
	check "lane $lane drains struct_pending_blocks and passes parity after crash + VACUUM" test \
		"$(sql "$p" "SELECT (struct_pending_blocks = 0)::text || '|' || (SELECT count(*) = 0 FROM sift.check('pt_idx', true))::text FROM sift.status('pt_idx')")" = "true|true"

	# Multi-partition parallel scan regression (>= 4 partitions, part_id = 1..4) with
	# pending deletes, L0 slabs, and CDDIR deltas across sift_col and sift_table.
	sql "$p" <<'SQL' >/dev/null || bail "mp setup $lane"
CREATE TABLE pt_mp (id int PRIMARY KEY, grp int NOT NULL, v int NOT NULL, payload text NOT NULL)
WITH (fillfactor = 50, autovacuum_enabled = false, parallel_workers = 4);
CREATE INDEX pt_mp_idx ON pt_mp USING sift_col (id, grp, v, payload)
WITH (key_order = 'id', track_changes = 'id');
SELECT sift._test_f2_split_many('pt_mp_idx', 1, NULL, 3, 5000);
INSERT INTO pt_mp
SELECT i, i % 17, i % 100, repeat('a', 32)
FROM generate_series(1, 20000) i
WHERE ((i - 1) % 5000) < 4990;
ANALYZE pt_mp;

UPDATE pt_mp SET payload = repeat('b', 432) WHERE id BETWEEN 100 AND 220;
UPDATE pt_mp SET payload = repeat('b', 432) WHERE id BETWEEN 5100 AND 5220;
UPDATE pt_mp SET payload = repeat('b', 432) WHERE id BETWEEN 10100 AND 10220;
UPDATE pt_mp SET payload = repeat('b', 432) WHERE id BETWEEN 15100 AND 15220;
DELETE FROM pt_mp WHERE id IN (50, 51, 52, 5050, 5051, 5052, 10050, 10051, 10052, 15050, 15051, 15052);
INSERT INTO pt_mp
SELECT g, g % 17, g % 100, 'l0'
FROM (VALUES (4991),(4992),(9991),(9992),(14991),(14992),(19991),(19992)) v(g);

CREATE TABLE pt_mp_tbl (id int NOT NULL, grp int NOT NULL, v int NOT NULL, payload text NOT NULL)
USING sift_table WITH (parallel_workers = 4, autovacuum_enabled = false);
SELECT sift.table_set_option('pt_mp_tbl', 'key_order', 'id');
SELECT sift._test_f2_split_many('pt_mp_tbl', 1, NULL, 3, 5000);
INSERT INTO pt_mp_tbl
SELECT i, i % 17, i % 100, repeat('a', 32)
FROM generate_series(1, 20000) i
WHERE ((i - 1) % 5000) < 4990;
ANALYZE pt_mp_tbl;
UPDATE pt_mp_tbl SET payload = repeat('b', 432) WHERE id BETWEEN 100 AND 220;
UPDATE pt_mp_tbl SET payload = repeat('b', 432) WHERE id BETWEEN 5100 AND 5220;
UPDATE pt_mp_tbl SET payload = repeat('b', 432) WHERE id BETWEEN 10100 AND 10220;
UPDATE pt_mp_tbl SET payload = repeat('b', 432) WHERE id BETWEEN 15100 AND 15220;
DELETE FROM pt_mp_tbl WHERE id IN (50, 51, 52, 5050, 5051, 5052, 10050, 10051, 10052, 15050, 15051, 15052);
INSERT INTO pt_mp_tbl
SELECT g, g % 17, g % 100, 'l0'
FROM (VALUES (4991),(4992),(9991),(9992),(14991),(14992),(19991),(19992)) v(g);
SQL

	local mp_state
	mp_state=$(sql "$p" "
		SELECT (count(*) = 4)::text || '|' || (count(*) FILTER (WHERE has_slab) = 4)::text || '|' || (count(*) FILTER (WHERE has_pending) = 4)::text
		FROM sift._test_f2_partitions('pt_mp_idx')")
	check "lane $lane multi-partition setup has 4 partitions with slabs and pending deletes ($mp_state)" \
		test "$mp_state" = "true|true|true"

	local mp_heap mp_par_agg mp_par_topn mp_tbl_ser mp_tbl_par
	mp_heap=$(sql "$p" "SET max_parallel_workers_per_gather = 0; SET enable_indexscan = off; SET enable_bitmapscan = off; SET sift.enable_agg = off; SELECT grp, count(*), sum(v), sum(length(payload)) FROM pt_mp GROUP BY grp ORDER BY grp")
	mp_par_agg=$(sql "$p" "SET max_parallel_workers_per_gather = 4; SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0; SET min_parallel_table_scan_size = 0; SET min_parallel_index_scan_size = 0; SET sift.enable_agg = on; SET sift.agg_force = on; SELECT grp, count(*), sum(v), sum(length(payload)) FROM pt_mp GROUP BY grp ORDER BY grp")
	mp_par_topn=$(sql "$p" "SET max_parallel_workers_per_gather = 4; SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0; SET min_parallel_table_scan_size = 0; SET min_parallel_index_scan_size = 0; SET sift.enable_agg = on; SET sift.agg_force = on; SELECT id, v FROM pt_mp WHERE id > 0 ORDER BY v DESC, id LIMIT 25")
	local mp_heap_topn
	mp_heap_topn=$(sql "$p" "SET max_parallel_workers_per_gather = 0; SET enable_indexscan = off; SET enable_bitmapscan = off; SET sift.enable_agg = off; SELECT id, v FROM pt_mp WHERE id > 0 ORDER BY v DESC, id LIMIT 25")
	check "lane $lane 4-partition parallel sift_col agg + topn match heap" \
		test "$mp_par_agg" = "$mp_heap" -a "$mp_par_topn" = "$mp_heap_topn"

	mp_tbl_ser=$(sql "$p" "SET max_parallel_workers_per_gather = 0; SET sift.enable_agg = off; SELECT grp, count(*), sum(v), sum(length(payload)) FROM pt_mp_tbl GROUP BY grp ORDER BY grp")
	mp_tbl_par=$(sql "$p" "SET max_parallel_workers_per_gather = 4; SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0; SET min_parallel_table_scan_size = 0; SET sift.enable_agg = off; SELECT grp, count(*), sum(v), sum(length(payload)) FROM pt_mp_tbl GROUP BY grp ORDER BY grp")
	local mp_tbl_agg mp_bmap mp_chk
	mp_tbl_agg=$(sql "$p" "SET max_parallel_workers_per_gather = 4; SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0; SET min_parallel_table_scan_size = 0; SET sift.enable_agg = on; SET sift.agg_force = on; SELECT grp, count(*), sum(v), sum(length(payload)) FROM pt_mp_tbl GROUP BY grp ORDER BY grp")
	mp_bmap=$(sql "$p" "SET max_parallel_workers_per_gather = 4; SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0; SET min_parallel_table_scan_size = 0; SET min_parallel_index_scan_size = 0; SET enable_seqscan = off; SET enable_indexscan = off; SET enable_bitmapscan = on; SET sift.enable_agg = off; SELECT grp, count(*), sum(v), sum(length(payload)) FROM pt_mp GROUP BY grp ORDER BY grp")
	mp_chk=$(sql "$p" "SELECT ((SELECT count(*) FROM sift.check('pt_mp_idx', true)) + (SELECT count(*) FROM sift.check('pt_mp_tbl', true)))")
	check "lane $lane 4-partition parallel sift_table seq+agg and sift_col bitmap match heap ($mp_chk)" \
		test "$mp_tbl_par" = "$mp_tbl_ser" -a "$mp_tbl_agg" = "$mp_tbl_ser" -a "$mp_tbl_par" = "$mp_heap" -a "$mp_bmap" = "$mp_heap" -a "$mp_chk" = 0

	# Partial-room CDDIR overflow (0 < fit < n) error-unwind test:
	# Fill dir_head to fit = 1 (143 entries on CDDIR v2 with 1 cov/page, 249 on CDDIR v1),
	# force cddir_ovf_split on a multi-page UPDATE (n >= 2),
	# then prove subsequent UPDATEs, sift.check(), and reads remain 100% intact.
	sql "$p" <<'SQL' >/dev/null || bail "ovf setup $lane"
CREATE TABLE pt_ovf (id int PRIMARY KEY, v int NOT NULL, payload text NOT NULL)
WITH (fillfactor = 50, autovacuum_enabled = false, parallel_workers = 0);
INSERT INTO pt_ovf
SELECT i, i % 100, 'a' || (SELECT string_agg(encode(sha512((i * 20 + j)::text::bytea), 'base64'), '') FROM generate_series(1, 18) j)
FROM generate_series(1, 10000) i;
CREATE INDEX pt_ovf_idx ON pt_ovf USING sift_col (id, v, payload)
WITH (key_order = 'id', track_changes = 'id');
VACUUM (FREEZE, ANALYZE) pt_ovf;
CREATE PROCEDURE pt_fill_ovf() LANGUAGE plpgsql AS $$
DECLARE
	cur int;
	target int := 249;
	k int := 1;
	step int;
BEGIN
	LOOP
		SELECT coalesce(sum(nblocks), 0)::int INTO cur FROM sift.col_extents('pt_ovf_idx') WHERE what = 'col_delta';
		IF cur >= 5 AND (meta_compat('pt_ovf_idx') & (1::bigint << 26)) <> 0 THEN
			target := 143;
		END IF;
		EXIT WHEN cur >= target;
		step := CASE WHEN cur < target - 9 THEN 16 ELSE 1 END;
		UPDATE pt_ovf SET payload = repeat(md5(id::text), 16) WHERE id BETWEEN k AND k + step - 1;
		COMMIT;
		k := k + step;
		IF k > 8000 THEN
			RAISE EXCEPTION 'pt_fill_ovf ran out of ids at cur=% target=%', cur, target;
		END IF;
	END LOOP;
END $$;
CALL pt_fill_ovf();
SQL
	local ovf_target ovf_pages ovf_err ovf_chk_pre
	ovf_target=$(sql "$p" "SELECT CASE WHEN (meta_compat('pt_ovf_idx') & (1::bigint << 26)) <> 0 THEN 143 ELSE 249 END")
	ovf_pages=$(sql "$p" "SELECT coalesce(sum(nblocks), 0) FROM sift.col_extents('pt_ovf_idx') WHERE what = 'col_delta'")
	ovf_err=$(sql "$p" "
		SET sift.test_dsm_fail = 'cddir_ovf_split';
		UPDATE pt_ovf SET payload = repeat(md5((id + 10000)::text), 16) WHERE id BETWEEN 8001 AND 8050;" 2>&1 || true)
	ovf_chk_pre=$(sql "$p" "SELECT count(*) FROM sift.check('pt_ovf_idx', true)")
	sql "$p" <<'SQL' >/dev/null || bail "ovf followup $lane"
UPDATE pt_ovf SET payload = repeat(md5((id + 20000)::text), 16) WHERE id BETWEEN 8001 AND 8050;
SQL
	local ovf_idx_read ovf_heap_read ovf_chk ovf_pages_post
	ovf_idx_read=$(sql "$p" "SET enable_seqscan = off; SELECT count(*), sum(v), sum(length(payload)) FROM pt_ovf")
	ovf_heap_read=$(sql "$p" "SET enable_seqscan = on; SET enable_bitmapscan = off; SELECT count(*), sum(v), sum(length(payload)) FROM pt_ovf")
	ovf_chk=$(sql "$p" "SELECT count(*) FROM sift.check('pt_ovf_idx', true)")
	ovf_pages_post=$(sql "$p" "SELECT coalesce(sum(nblocks), 0) FROM sift.col_extents('pt_ovf_idx') WHERE what = 'col_delta'")
	check "lane $lane partial-room CDDIR overflow (0 < fit=1 < n) unwinds cleanly (pages=$ovf_pages->$ovf_pages_post)" \
		test "$ovf_pages" = "$ovf_target" -a "$ovf_err" != "${ovf_err#*cddir_ovf_split}" -a "$ovf_chk_pre" = 0 -a "$ovf_chk" = 0 -a "$ovf_idx_read" = "$ovf_heap_read" -a "$ovf_pages_post" -ge "$((ovf_target + 3))"

	# Post-WAL manifest_drop_snap and pre-commit manifest_held fault injection on tail-backed
	# in-place PartTail (L0 insert / pend_del delete) and CDDIR append commits.
	sql "$p" "SET enable_seqscan = off; SELECT count(*) FROM pt_rows;" >/dev/null || bail "warm snap $lane"
	local fi_l0 fi_del fi_cd_snap fi_cd_held fi_chk fi_par_idx fi_par_heap
	fi_l0=$(sql "$p" "SET sift.test_dsm_fail = 'manifest_held'; INSERT INTO pt_rows VALUES (25001, 1, 'fail_l0');" 2>&1 || true)
	fi_del=$(sql "$p" "SET sift.test_dsm_fail = 'manifest_drop_snap'; DELETE FROM pt_rows WHERE id = 10;" 2>&1 || true)
	fi_cd_snap=$(sql "$p" "SET sift.test_dsm_fail = 'manifest_drop_snap'; UPDATE pt_rows SET payload = 'z' || repeat(md5(id::text), 14) WHERE id BETWEEN 101 AND 300;" 2>&1 || true)
	fi_cd_held=$(sql "$p" "SET sift.test_dsm_fail = 'manifest_held'; UPDATE pt_rows SET payload = 'y' || repeat(md5(id::text), 14) WHERE id BETWEEN 401 AND 600;" 2>&1 || true)
	fi_chk=$(sql "$p" "SELECT count(*) FROM sift.check('pt_idx', true)")
	fi_par_idx=$(sql "$p" "SET enable_seqscan = off; SELECT count(*), sum(v), sum(length(payload)) FROM pt_rows")
	fi_par_heap=$(sql "$p" "SET enable_seqscan = on; SET enable_bitmapscan = off; SELECT count(*), sum(v), sum(length(payload)) FROM pt_rows")
	check "lane $lane tail-backed manifest_held + manifest_drop_snap fail cleanly (L0+PD+CDDIR)" \
		test "$fi_l0" != "${fi_l0#*manifest_held}" -a "$fi_del" != "${fi_del#*manifest_drop_snap}" -a \
			"$fi_cd_snap" != "${fi_cd_snap#*manifest_drop_snap}" -a "$fi_cd_held" != "${fi_cd_held#*manifest_held}"
	check "lane $lane tail-backed fault injection leaves pt_idx clean and matching heap ($fi_chk)" \
		test "$fi_chk" = 0 -a "$fi_par_idx" = "$fi_par_heap" -a \
			"$(sql "$p" "SELECT count(*) FROM pt_rows WHERE id = 25001")" = 0 -a \
			"$(sql "$p" "SELECT count(*) FROM pt_rows WHERE payload LIKE 'z%' OR payload LIKE 'y%'")" = 0

	# Hydrated reader consistency across concurrent pending-delete fold + hot-only tail without col_delta:
	# 1) Pending-delete + L0-slab partition with 0 col_delta keeps col_delta=0 and passes sift.check().
	# 2) Cursor hydrated at partition 1 keeps its pre-fold pd_head for partition 2 after concurrent DELETE + VACUUM folds pd_head.
	sql "$p" <<'SQL' >/dev/null || bail "hyd setup $lane"
CREATE TABLE pt_hyd (id int NOT NULL, v int NOT NULL) WITH (autovacuum_enabled = off);
CREATE INDEX pt_hyd_idx ON pt_hyd USING sift_col (id, v) WITH (key_order = 'id', track_changes = 'id');
SELECT sift._test_f2_split_many('pt_hyd_idx', 1, NULL, 1, 1001);
INSERT INTO pt_hyd SELECT i, i % 10 FROM generate_series(1, 2000) i;
VACUUM (FREEZE, ANALYZE) pt_hyd;
DELETE FROM pt_hyd WHERE id IN (1500, 1501);
INSERT INTO pt_hyd VALUES (2001, 1);
SQL
	local hyd_ext
	hyd_ext=$(sql "$p" "
		SELECT (coalesce(sum(nblocks) FILTER (WHERE what = 'part_tail'), 0) > 0)::text || '|' ||
		       (coalesce(sum(nblocks) FILTER (WHERE what = 'col_delta'), 0) = 0)::text || '|' ||
		       (SELECT count(*) = 0 FROM sift.check('pt_hyd_idx', true))::text
		FROM sift.col_extents('pt_hyd_idx')")
	check "lane $lane hot PartTail without col_delta stays clean with col_delta=0 ($hyd_ext)" \
		test "$hyd_ext" = "true|true|true"

	sess_open "$p" "hyd_r_$lane"
	sess_say "hyd_r_$lane" "BEGIN ISOLATION LEVEL REPEATABLE READ; SET enable_seqscan = off; SET enable_bitmapscan = off; DECLARE hyd_cur NO SCROLL CURSOR FOR SELECT id FROM pt_hyd WHERE id > 0 ORDER BY id; FETCH 1 FROM hyd_cur; \\echo HYD_READY"
	wait_for "grep -q '^HYD_READY$' '$(dir "$p")/hyd_r_$lane.out'" 30
	sql "$p" "DELETE FROM pt_hyd WHERE id = 1600" "VACUUM pt_hyd" >/dev/null || bail "hyd vacuum $lane"
	sess_say "hyd_r_$lane" "FETCH ALL FROM hyd_cur; COMMIT; \\echo HYD_DONE"
	wait_for "grep -q '^HYD_DONE$' '$(dir "$p")/hyd_r_$lane.out'" 30
	sess_close "hyd_r_$lane"
	local hyd_dead hyd_live hyd_chk
	hyd_dead=$(grep -cE '^(1500|1501)$' "$(dir "$p")/hyd_r_$lane.out" || true)
	hyd_live=$(grep -c '^1600$' "$(dir "$p")/hyd_r_$lane.out" || true)
	hyd_chk=$(sql "$p" "SELECT count(*) FROM sift.check('pt_hyd_idx', true)")
	check "lane $lane hydrated sift_col reader keeps pre-fold pending deletes across concurrent VACUUM (dead=$hyd_dead live=$hyd_live chk=$hyd_chk)" \
		test "$hyd_dead" = 0 -a "$hyd_live" = 1 -a "$hyd_chk" = 0
}

run_lane 0
run_lane 1
plan_l0_after_tail_creation pt_p1
finish
