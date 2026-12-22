#!/usr/bin/env bash
# rc9-maint-l: pre-compute scope admission, parallel/serial continuation across
# reusable boundaries without duplicate decoding, explicit incomplete status on
# manual sift.maintain(), lock contention, concurrent compaction, standby pacing.
. "${SIFT_REPO:?}/test/t/lib/common.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and testing functions'
	exit 0
fi

done_testing

p=rc9_maint_pri
s=rc9_maint_stby

node_init "$p" 1 "shared_preload_libraries = 'pg_sift'
wal_level = replica
max_wal_senders = 4
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = off
sift.enable_agg = on
sift.enable_scan = on
sift.agg_force = on
jit = off
max_parallel_workers = 4
max_parallel_maintenance_workers = 2
maintenance_work_mem = '8MB'"
node_start "$p" || bail "primary start failed"

sql "$p" <<'SQL' >/dev/null || bail "fixture setup failed"
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
CREATE EXTENSION pg_buffercache;
SET sift.test_limits = 'f2_granule_rows=64';

CREATE FUNCTION public.budgeted_step(regclass, int, int, OUT more bool, OUT step_bytes bigint, OUT wal_bytes bigint, OUT busy bool)
	LANGUAGE C STRICT AS 'pg_sift', 'sift_test_maint_budgeted_step';

CREATE FUNCTION public.dirty_blocks(regclass) RETURNS bigint LANGUAGE sql AS $$
	SELECT count(*) FROM pg_buffercache
	WHERE relfilenode = pg_relation_filenode($1)
	  AND reldatabase = (SELECT oid FROM pg_database WHERE datname = current_database())
	  AND relforknumber = 0 AND isdirty
$$;

CREATE FUNCTION public.except_all_parity(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
	a text[];
	b text[];
	diffs bigint;
BEGIN
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.enable_scan = on;
	EXECUTE format('SELECT ARRAY(SELECT r::text FROM (%s) r)', q) INTO a;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_scan = off;
	EXECUTE format('SELECT ARRAY(SELECT r::text FROM (%s) r)', q) INTO b;
	SELECT count(*) INTO diffs FROM (
		(SELECT unnest(a) EXCEPT ALL SELECT unnest(b))
		UNION ALL
		(SELECT unnest(b) EXCEPT ALL SELECT unnest(a))
	) d;
	RETURN diffs = 0 AND coalesce(array_length(b, 1), 0) > 0;
END $$;

CREATE TABLE member_groups (
	member_id int,
	group_id int,
	PRIMARY KEY (member_id, group_id)
) WITH (autovacuum_enabled = false);
INSERT INTO member_groups SELECT i, 1 + (i % 4) FROM generate_series(1, 32) i;

CREATE TABLE records (
	id int PRIMARY KEY,
	member_id int NOT NULL,
	grp int NOT NULL,
	day date NOT NULL,
	val int NOT NULL,
	tag text NOT NULL
) WITH (autovacuum_enabled = false);

CREATE INDEX records_base ON records USING sift_col (id, member_id, grp, day, val, tag)
	WITH (key_order = 'id', preagg = 'off', track_changes = 'ctid');
SELECT sift._test_f2_split_many('records_base', 1, NULL, 3, 2048) \g /dev/null

INSERT INTO records
SELECT g, 1 + (g % 32), g % 16, DATE '2025-01-01' + (g % 90), (g % 100) + 1, md5(g::text)
FROM generate_series(1, 8192) g;
VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) records;
VACUUM (FREEZE, ANALYZE) member_groups;

SELECT sift._test_f2_stage_flush('records_base') \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('records_base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('records_base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM (SELECT * FROM sift._test_f2_partitions('records_base') WHERE l0_parts > 0) p
CROSS JOIN LATERAL sift._test_f2_compact('records_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('records_base', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE c.done \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('records_base') p
CROSS JOIN LATERAL sift._test_f2_compact('records_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('records_base', p.part_id, p.key_lo) WHERE level = 1)) c
WHERE c.done \g /dev/null

CREATE INDEX records_pa ON records USING sift_preagg (grp) INCLUDE (val)
	WITH (granularity = 'granule', refresh = 'manual');
CREATE INDEX records_scope ON records USING sift_scope (member_id, day)
	WITH (base = 'records_base', pairs = 'member_groups(member_id, group_id)', measures = 'val', refresh = 'manual');

CREATE TABLE items_tbl (
	id int,
	member_id int,
	day date,
	val int
) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO items_tbl SELECT g, 1 + (g % 32), DATE '2025-01-01' + (g % 30), g % 50
FROM generate_series(1, 1024) g;
VACUUM (FREEZE, ANALYZE) items_tbl;
CREATE INDEX items_scope ON items_tbl USING sift_scope (member_id, day)
	WITH (pairs = 'member_groups(member_id, group_id)', measures = 'val', refresh = 'manual');
SQL

# 1. Pre-compute scope admission: tight headroom defers before compute with 0 dirty blocks and 0 WAL.
sql "$p" "UPDATE member_groups SET group_id = 5 WHERE member_id = 1" "VACUUM FREEZE member_groups" "CHECKPOINT" >/dev/null || bail "scope edit failed"
before_mv=$(sql "$p" "SELECT manifest_version FROM sift._test_f2_meta('records_scope')")
before_dirty=$(sql "$p" "SELECT dirty_blocks('records_scope')")
seed=$(((64 << 20) - 16448))
out=$(sql "$p" "SELECT more, step_bytes <= (64 << 20), step_bytes - wal_bytes = $seed FROM budgeted_step('records_scope', 10, $seed)") || bail "tight scope step failed"
check "tight headroom defers scope before compute within cap" test "$out" = 't|t|t'
after_meta=$(sql "$p" "SELECT manifest_version, dirty_blocks('records_scope') FROM sift._test_f2_meta('records_scope')")
check "deferred scope leaves manifest and dirty buffers unchanged" test "$after_meta" = "$before_mv|$before_dirty"
out=$(sql "$p" "SELECT NOT busy, status FROM sift.maintain('records_scope')") || bail "manual scope maintain failed"
check "manual sift.maintain on scope reports done when complete" test "$out" = 't|done'

# 2. Scope refresh over a sift_table with L0 slab (caf7286176 / 09d51d799c) and busy status under lock contention.
sql "$p" "INSERT INTO items_tbl VALUES (2000, 1, DATE '2025-01-01', 10)" >/dev/null || bail "items_tbl insert failed"
out=$(sql "$p" "SELECT busy, status FROM sift.maintain('items_scope')") || bail "scope maintain with L0 failed"
check "manual sift.maintain reports done when sift_table has unflushed L0" test "$out" = 'f|done'
sql "$p" "VACUUM (FREEZE) items_tbl" "SELECT sift.maintain('items_tbl')" >/dev/null || bail "items_tbl compact failed"
out=$(sql "$p" "SELECT busy, status FROM sift.maintain('items_scope')") || bail "items_scope maintain after compact failed"
check "manual sift.maintain reports done once L0 is compacted" test "$out" = 'f|done'

sess_open "$p" locker
sess_say locker "BEGIN; ALTER INDEX records_pa SET (refresh = 'manual'); \\echo held"
wait_for "grep -qx held '$(dir "$p")/locker.out'" 10 || bail "locker did not acquire index lock"
out=$(sql "$p" "SELECT busy, status FROM sift.maintain('records_pa')") || bail "locked maintain failed"
check "manual sift.maintain reports busy status under lock contention" test "$out" = 't|busy'
sess_say locker "ROLLBACK;"
sess_close locker

# 3. Constrained budget + parallel/serial continuation + standby pacing + concurrent compaction:
# Dirty 18 granules in each of the 4 L1 parts (72 granules * 64 rows = 4608 dirty rows total)
# so changed-granule admission (candidate_bytes + est_rewrite_bytes) exceeds both
# step_headroom (max part_bytes + 4096) and the 64kB maintenance_work_mem cap.
dirty_rows=$((72 * 64))
sql "$p" "DELETE FROM records WHERE ((id - 1) / 64) % 32 < 18 AND id % 64 = 10" \
	"VACUUM (FREEZE) records" >/dev/null || bail "dirty 72 granules failed"

# Hold a standby snapshot during maintenance to exercise standby pacing.
node_clone "$p" "$s" 2 "hot_standby_feedback = on
wal_receiver_status_interval = 1"
node_start "$s" || bail "standby start failed"
sess_open "$s" stby_snap
sess_say stby_snap "BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM records;"

# Seed budget so step 1 processes a strict subset of dirty parts in parallel,
# step 2 resumes in parallel from the persisted non-empty cursor,
# and step 3 drains in serial with 0 duplicate decoding.
part_bytes=$(sql "$p" "SELECT max(bytes) FROM sift.parts('records_base') WHERE level > 0")
[[ -n $part_bytes && $part_bytes -gt 0 ]] || bail "could not read base part size"
step_headroom=$((part_bytes + 4096))
step_seed=$(((64 << 20) - step_headroom))

out=$(sql "$p" <<SQL
SET sift.test_limits = 'f2_granule_rows=64';
SET max_parallel_maintenance_workers = 2;
SELECT sift.stats_reset() \g /dev/null
SELECT more, busy FROM budgeted_step('records_pa', 10, $step_seed) \gset s1_
SELECT workers_launched AS w1 FROM sift._test_build_stats() \gset
SELECT value AS r1 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned' \gset
SELECT :'s1_more', NOT :'s1_busy'::bool, :w1 >= 1, :r1 > 0 AND :r1 < $dirty_rows, :r1;
SQL
) || bail "step 1 parallel bounded refresh failed"
IFS='|' read -r s1_more s1_ok s1_par s1_partial r1 <<<"$out"
check "step 1 returns incomplete (more) under constrained budget" test "$s1_more|$s1_ok" = 't|t'
check "step 1 ran parallel incremental refresh on partial slice (r1=$r1)" test "$s1_par|$s1_partial" = 't|t'

out=$(sql "$p" <<SQL
SET sift.test_limits = 'f2_granule_rows=64';
SET max_parallel_maintenance_workers = 2;
SELECT sift.stats_reset() \g /dev/null
SELECT more, busy FROM budgeted_step('records_pa', 10, $step_seed) \gset s2_
SELECT workers_launched AS w2 FROM sift._test_build_stats() \gset
SELECT value AS r2 FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned' \gset
SELECT :'s2_more', NOT :'s2_busy'::bool, :w2 >= 1, :r2 > 0, :r2;
SQL
) || bail "step 2 parallel resume failed"
IFS='|' read -r s2_more s2_ok s2_par s2_prog r2 <<<"$out"
check "step 2 resumed in parallel with non-empty cursor (w>=1, r2=$r2)" test "$s2_ok|$s2_par|$s2_prog" = 't|t|t'

# Drain any remaining work via manual sift.maintain() in serial (max_parallel_maintenance_workers = 0)
# and verify explicit status progression until 'done'.
r_rest=0
saw_done=f
for iter in 1 2 3 4 5 6; do
	out=$(sql "$p" <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
SET max_parallel_maintenance_workers = 0;
SET maintenance_work_mem = '64kB';
SELECT sift.stats_reset() \g /dev/null
SELECT busy, status FROM sift.maintain('records_pa') \gset m_
SELECT value AS rr FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned' \gset
SELECT :'m_busy', :'m_status', :rr;
SQL
) || bail "serial drain iter $iter failed"
	IFS='|' read -r m_busy m_status rr <<<"$out"
	r_rest=$((r_rest + rr))
	if [[ $m_status == done ]]; then
		saw_done=t
		break
	fi
	[[ $m_status == more || $m_status == deferred ]] || bail "unexpected status=$m_status on iter $iter"
done
total_rescanned=$((r1 + r2 + r_rest))
check "manual sift.maintain drained to explicit done status" test "$saw_done" = t
check "zero duplicate decoding across parallel + parallel-resume + serial claims ($total_rescanned == $dirty_rows)" test "$total_rescanned" -eq "$dirty_rows"

# Verify manual sift.maintain() completes synchronously across internal quanta under tight maintenance_work_mem
# (b843fca5d4 / be5d9a3b09 / 40deb8d7f1).
sql "$p" "DELETE FROM records WHERE ((id - 1) / 64) % 32 < 18 AND id % 64 = 15" "VACUUM (FREEZE) records" >/dev/null || bail "dirty 72 granules failed"
out=$(sql "$p" <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
SET max_parallel_maintenance_workers = 2;
SET maintenance_work_mem = '64kB';
SELECT sift.stats_reset() \g /dev/null
SELECT busy, status FROM sift.maintain('records_pa') \gset m1_
SELECT value AS m1_r FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned' \gset
SELECT :'m1_busy', :'m1_status', :m1_r;
SQL
) || bail "manual bounded maintain step 1 failed"
IFS='|' read -r m1_busy m1_status m1_r <<<"$out"
check "manual sift.maintain completes synchronously under tight budget (m1_r=$m1_r)" test "$m1_busy|$m1_status" = 'f|done'
m_tot=$m1_r
m_done=f
for iter in 1 2 3 4; do
	out=$(sql "$p" <<'SQL'
SET sift.test_limits = 'f2_granule_rows=64';
SET max_parallel_maintenance_workers = 2;
SET maintenance_work_mem = '64kB';
SELECT sift.stats_reset() \g /dev/null
SELECT busy, status FROM sift.maintain('records_pa') \gset m2_
SELECT value AS m2_r FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned' \gset
SELECT :'m2_busy', :'m2_status', :m2_r;
SQL
) || bail "manual bounded maintain drain iter $iter failed"
	IFS='|' read -r m2_busy m2_status m2_r <<<"$out"
	m_tot=$((m_tot + m2_r))
	if [[ $m2_status == done ]]; then
		m_done=t
		break
	fi
	[[ $m2_status == more ]] || bail "unexpected status=$m2_status on manual drain iter $iter"
done
check "manual sift.maintain drains to done on follow-up calls" test "$m_done" = t
check "zero duplicate decoding across manual bounded claims ($m_tot == $dirty_rows)" test "$m_tot" -eq "$dirty_rows"

# 4. Release standby snapshot so quarantine backpressure clears, then concurrent compaction + manual maintain + standby parity.
sess_say stby_snap "COMMIT;"
sess_close stby_snap
post_xid=$(sql "$p" "SELECT pg_current_xact_id()::text::bigint")
wait_for "[[ \$(sql \"\$p\" \"SELECT xmin IS NULL OR xmin::text::bigint >= $post_xid FROM pg_replication_slots WHERE slot_name = 'rc9_maint_stby'\") == t ]]" 10 || bail "standby feedback xmin did not advance"

sql "$p" <<'SQL' >/dev/null || bail "concurrent compaction setup failed"
INSERT INTO records SELECT 9000 + g, 1 + (g % 32), g % 16, DATE '2025-02-01' + (g % 28), (g % 50) + 1, md5((9000 + g)::text)
FROM generate_series(1, 256) g;
VACUUM (FREEZE) records;
SELECT sift._test_f2_stage_flush('records_base') \g /dev/null
SELECT count(*) FROM sift._test_f2_partitions('records_base') p
WHERE p.has_slab AND sift._test_f2_slab_flush('records_base', p.part_id, p.key_lo) \g /dev/null
SELECT count(*) FROM (SELECT * FROM sift._test_f2_partitions('records_base') WHERE l0_parts > 0) p
CROSS JOIN LATERAL sift._test_f2_compact('records_base', p.part_id, p.key_lo,
	ARRAY(SELECT part_gen FROM sift._test_f2_parts('records_base', p.part_id, p.key_lo) WHERE level = 0)) c
WHERE c.done \g /dev/null
SQL

out=$(sql "$p" "SELECT busy, status FROM sift.maintain('records_pa')") || bail "post-compaction pa maintain failed"
check "post-compaction records_pa maintain reports done" test "$out" = 'f|done'
out=$(sql "$p" "SELECT busy, status FROM sift.maintain('records_scope')") || bail "post-compaction scope maintain failed"
check "post-compaction records_scope maintain reports done" test "$out" = 'f|done'

# Wait for standby to catch up to primary WAL LSN.
pri_lsn=$(sql "$p" "SELECT pg_current_wal_lsn()")
wait_for "[[ \$(sql $s \"SELECT pg_last_wal_replay_lsn() >= '$pri_lsn'::pg_lsn\") == t ]]" 20 || bail "standby replay lag"

for rel in records_base records_pa records_scope items_tbl items_scope; do
	check "sift.check clean on $rel" test "$(sql "$p" "SELECT count(*) FROM sift.check('$rel', true)")" = 0
done

check "primary preagg EXCEPT ALL parity" test "$(sql "$p" "SELECT except_all_parity('SELECT grp, count(*), sum(val) FROM records GROUP BY grp')")" = t
check "primary scope EXCEPT ALL parity" test "$(sql "$p" "SELECT except_all_parity('SELECT count(*), sum(val) FROM records WHERE member_id IN (SELECT member_id FROM member_groups WHERE group_id = 2)')")" = t
check "primary items_scope EXCEPT ALL parity" test "$(sql "$p" "SELECT except_all_parity('SELECT count(*), sum(val) FROM items_tbl WHERE member_id IN (SELECT member_id FROM member_groups WHERE group_id = 2)')")" = t
check "standby preagg EXCEPT ALL parity" test "$(sql "$s" "SELECT except_all_parity('SELECT grp, count(*), sum(val) FROM records GROUP BY grp')")" = t
check "standby scope EXCEPT ALL parity" test "$(sql "$s" "SELECT except_all_parity('SELECT count(*), sum(val) FROM records WHERE member_id IN (SELECT member_id FROM member_groups WHERE group_id = 2)')")" = t

finish
