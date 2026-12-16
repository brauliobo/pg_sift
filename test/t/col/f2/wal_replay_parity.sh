#!/usr/bin/env bash
# Crash and physical standby WAL replay parity for batched derived retirement,
# streamed directory/epoch writes, and batched F1 freelist chain writes:
# 1. Stream primary -> hot standby with wal_consistency_checking = 'generic'.
# 2. Run derived build (external epoch chain + streamed dir leaves), derived
#    refresh + batched retirement, and multi-page F1 freelist sweep.
# 3. Verify standby catchup, sift.check() on primary & standby, and EXCEPT ALL
#    parity against heap on both nodes.
# 4. Run another refresh + retirement on primary, crash primary immediately,
#    restart with WAL replay, and verify sift.check() + EXCEPT ALL parity.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 10

node_init primary 2 "autovacuum = off
wal_level = replica
max_wal_senders = 4
wal_keep_size = 64MB
wal_consistency_checking = 'generic'
sift.test_create_format1 = off
sift.async_maintenance = off
sift.test_limits = 'f2_granule_rows=64'"
node_start primary || bail "primary start failed"

sql primary "CREATE EXTENSION pg_sift_test CASCADE" >/dev/null || bail "extension setup failed"

node_clone primary standby 3 "wal_consistency_checking = 'generic'
hot_standby_feedback = on"
node_start standby || bail "standby start failed"
ok "standby streaming from base backup"

# 1. Build 280-part columnar + derived preagg index (> EPOCH_CAP=253)
sql primary \
	"CREATE TABLE events (id int PRIMARY KEY, grp int NOT NULL, val int NOT NULL) WITH (autovacuum_enabled = off)" \
	"CREATE INDEX events_col ON events USING sift_col (id, grp, val) WITH (key_order = 'id', preagg = 'off', track_changes = 'id')" \
	"SELECT sift._test_f2_split_many('events_col', 1, NULL, 279, 256)" \
	"INSERT INTO events SELECT g, g % 8, (g % 97) + 1 FROM generate_series(0, 71679) g" \
	"VACUUM (FREEZE, ANALYZE, INDEX_CLEANUP off) events" \
	"SELECT count(*) FROM sift._test_f2_partitions('events_col') p
		WHERE p.has_slab AND sift._test_f2_slab_flush('events_col', p.part_id, p.key_lo)" \
	"SELECT count(*) FROM sift._test_f2_partitions('events_col') p
		CROSS JOIN LATERAL sift._test_f2_compact('events_col', p.part_id, p.key_lo,
			ARRAY(SELECT part_gen FROM sift._test_f2_parts('events_col', p.part_id, p.key_lo) WHERE level = 0)) c
		WHERE p.l0_parts > 0 AND c.done" \
	"CREATE INDEX events_pa ON events USING sift_preagg (grp) INCLUDE (val) WITH (granularity = 'granule', refresh = 'manual')" \
	>/dev/null || bail "derived build failed"

# 2. Dirty all 280 partitions -> full derived refresh + batched retirement
sql primary \
	"UPDATE events SET val = val + 3 WHERE (id % 256) = 17" \
	"VACUUM events" \
	"SELECT count(*) FROM sift._test_f2_partitions('events_col') p
		WHERE p.has_slab AND sift._test_f2_slab_flush('events_col', p.part_id, p.key_lo)" \
	"SELECT count(*) FROM sift._test_f2_partitions('events_col') p
		CROSS JOIN LATERAL sift._test_f2_compact('events_col', p.part_id, p.key_lo,
			ARRAY(SELECT part_gen FROM sift._test_f2_parts('events_col', p.part_id, p.key_lo) WHERE level = 0)) c
		WHERE p.l0_parts > 0 AND c.done" \
	"SELECT * FROM sift.maintain('events_pa')" \
	>/dev/null || bail "derived refresh failed"

# 3. Multi-page F1 freelist chain write on primary
sql primary \
	"CREATE TABLE fl_rep (v int) WITH (autovacuum_enabled = off)" \
	"CREATE INDEX fl_rep_idx ON fl_rep USING sift_store_test (v)" \
	"DO \$\$
	 DECLARE i int;
	 BEGIN
	   FOR i IN 1..2600 LOOP
	     PERFORM sift._test_alloc('fl_rep_idx', 1, 1, 0);
	     PERFORM sift._test_seg_write('fl_rep_idx', 64, i);
	   END LOOP;
	 END \$\$;" \
	"SELECT sift._test_sweep('fl_rep_idx')" \
	>/dev/null || bail "freelist sweep failed"

catchup primary standby || bail "standby did not catch up"
ok "standby replayed batched derived refresh, retirement, and freelist chain"

# Verify primary & standby sift.check()
p_errs=$(sql primary "SELECT count(*) FROM sift.check('events_pa', true)")
check "primary sift.check('events_pa', true) passes ($p_errs)" test "$p_errs" = "0"

s_errs=$(sql standby "SELECT count(*) FROM sift.check('events_pa', true)")
check "standby sift.check('events_pa', true) passes ($s_errs)" test "$s_errs" = "0"

s_fl=$(sql standby "SELECT sift._test_check('fl_rep_idx')")
check "standby F1 store invariants hold with 0 orphans ($s_fl)" test "$s_fl" = "0"

# Verify EXCEPT ALL parity on primary and standby
p_ans=$(sql primary "SET sift.enable_agg = on" "SELECT grp, count(*), sum(val) FROM events GROUP BY grp ORDER BY grp" | tail -n 8)
s_ans=$(sql standby "SET sift.enable_agg = on" "SELECT grp, count(*), sum(val) FROM events GROUP BY grp ORDER BY grp" | tail -n 8)
h_ans=$(sql primary "SET sift.enable_agg = off" "SELECT grp, count(*), sum(val) FROM events GROUP BY grp ORDER BY grp" | tail -n 8)
check "primary derived answers match heap" test "$p_ans" = "$h_ans"
check "standby derived answers match heap after WAL replay" test "$s_ans" = "$h_ans"

# 4. Second refresh + immediate crash recovery on primary
sql primary \
	"DELETE FROM events WHERE (id % 256) = 33" \
	"VACUUM events" \
	"SELECT count(*) FROM sift._test_f2_partitions('events_col') p
		WHERE p.has_slab AND sift._test_f2_slab_flush('events_col', p.part_id, p.key_lo)" \
	"SELECT count(*) FROM sift._test_f2_partitions('events_col') p
		CROSS JOIN LATERAL sift._test_f2_compact('events_col', p.part_id, p.key_lo,
			ARRAY(SELECT part_gen FROM sift._test_f2_parts('events_col', p.part_id, p.key_lo) WHERE level = 0)) c
		WHERE p.l0_parts > 0 AND c.done" \
	"SELECT * FROM sift.maintain('events_pa')" \
	>/dev/null || bail "pre-crash refresh failed"

pg_ctl -D "$(dir primary)/data" -m immediate stop >/dev/null 2>&1 || bail "immediate stop failed"
node_start primary || bail "primary restart after crash failed"

c_errs=$(sql primary "SELECT count(*) FROM sift.check('events_pa', true)")
check "primary sift.check('events_pa', true) passes after crash replay ($c_errs)" test "$c_errs" = "0"

c_diff=$(sql primary "
	SET sift.enable_agg = on;
	CREATE TEMP TABLE cr_idx AS SELECT grp, count(*) AS cnt, sum(val) AS sv FROM events GROUP BY grp;
	SET sift.enable_agg = off;
	CREATE TEMP TABLE cr_hp  AS SELECT grp, count(*) AS cnt, sum(val) AS sv FROM events GROUP BY grp;
	SELECT count(*) FROM (
		(SELECT * FROM cr_idx EXCEPT ALL SELECT * FROM cr_hp)
		UNION ALL
		(SELECT * FROM cr_hp EXCEPT ALL SELECT * FROM cr_idx)
	) d;" | tail -n 1)
check "primary derived answers match heap via EXCEPT ALL after crash replay (diff=$c_diff)" test "$c_diff" = "0"

catchup primary standby || bail "standby did not catch up after primary crash recovery"
s_post=$(sql standby "SELECT count(*) FROM sift.check('events_pa', true)")
check "standby sift.check('events_pa', true) passes after primary crash recovery ($s_post)" test "$s_post" = "0"

finish
