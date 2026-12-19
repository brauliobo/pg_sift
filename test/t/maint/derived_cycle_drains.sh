#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing'; exit 0; fi

plan 27
node_init cycle 2 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.max_derived_workers = 1
sift.maintenance_naptime = 200
sift.derived_refresh_delay = '30min'
sift.test_limits = 'f2_granule_rows=64'
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 2
log_min_messages = debug1
jit = off"
node_start cycle || bail "start"
sql cycle <<'SQL' >/dev/null || bail "fixture"
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
SET max_parallel_maintenance_workers = 0;
CREATE TABLE memberships(member_id int, bucket int, PRIMARY KEY(member_id,bucket));
INSERT INTO memberships SELECT i,i%4 FROM generate_series(1,32) i;
CREATE TABLE labels(member_id int, label int, PRIMARY KEY(member_id,label));
INSERT INTO labels SELECT i,i%8 FROM generate_series(1,32) i;
CREATE INDEX membership_log ON memberships USING sift_col(member_id,bucket) WITH(track_changes='ctid');
CREATE INDEX label_log ON labels USING sift_col(member_id,label) WITH(track_changes='ctid');
CREATE TABLE samples(id int PRIMARY KEY, member_id int, day date, val int);
CREATE INDEX source_idx ON samples USING sift_col(id,member_id,day,val)
 WITH(key_order='id', preagg='off', track_changes='ctid');
SELECT sift._test_f2_split_many('source_idx',1,NULL,255,128);
INSERT INTO samples SELECT i,1+i%32,date '2025-01-01'+i%7,i%13 FROM generate_series(0,32767) i;
VACUUM (FREEZE,ANALYZE,INDEX_CLEANUP off) samples;
SELECT sift._test_f2_slab_flush('source_idx',part_id,key_lo)
 FROM sift._test_f2_partitions('source_idx') WHERE has_slab;
SELECT c.done FROM sift._test_f2_partitions('source_idx') p
 CROSS JOIN LATERAL sift._test_f2_compact('source_idx',p.part_id,p.key_lo,
 ARRAY(SELECT part_gen FROM sift._test_f2_parts('source_idx',p.part_id,p.key_lo) WHERE level=0)) c
 WHERE p.l0_parts>0;
SELECT format('CREATE INDEX roll%s ON samples USING sift_preagg(%s) INCLUDE(val)
 WITH(granularity=''granule'', refresh=''async'')',i,k)
 FROM unnest(ARRAY['member_id','day','member_id,day','day,member_id','member_id','day']) WITH ORDINALITY d(k,i) \gexec
CREATE INDEX slice_a ON samples USING sift_scope(member_id,day)
 WITH(pairs='memberships(member_id,bucket)', measures='val', refresh='async');
CREATE INDEX slice_b ON samples USING sift_scope(member_id,day)
 WITH(pairs='labels(member_id,label)', measures='val', refresh='async');
CREATE TABLE targets AS SELECT unnest(ARRAY['roll1','roll2','roll3','roll4','roll5','roll6','slice_a','slice_b']::regclass[]) r;
CREATE TABLE initial AS SELECT r,manifest_version FROM targets CROSS JOIN LATERAL sift._test_f2_meta(r) WITH NO DATA;
SQL
check "256 immutable sources" test "$(sql cycle "SELECT count(*) FROM sift.parts('source_idx') WHERE level>0")" = 256
for wave in 1 2; do
diag "wave=$wave"
wave_off=$(node_log cycle | wc -l)
sql cycle <<'SQL' >/dev/null || bail "committed changes"
TRUNCATE initial;
INSERT INTO initial SELECT r,manifest_version FROM targets CROSS JOIN LATERAL sift._test_f2_meta(r);
DO $$ DECLARE first_id int := (SELECT max(id)+1 FROM samples); BEGIN
 FOR i IN 1..8 LOOP
  INSERT INTO samples SELECT g,1+g%32,date '2025-01-01'+g%7,g%13
   FROM generate_series(first_id+128*i,first_id+127+128*i) g;
  UPDATE samples SET val=val+1 WHERE id=i*2048;
  IF i=4 THEN
   UPDATE memberships SET bucket=(bucket+1)%4 WHERE member_id=3;
   UPDATE labels SET label=(label+1)%8 WHERE member_id=5;
  END IF;
  COMMIT;
 END LOOP;
END $$;
SQL
base_idle() {
	[[ $(sql cycle "SELECT NOT EXISTS(SELECT FROM sift_internal.maint_queue() WHERE relation='source_idx'::regclass)") == t ]]
}
wait_for base_idle 30 || bail "base jobs did not settle"
slots=$(sql cycle "SELECT count(*) FROM sift_internal.maint_queue() JOIN targets ON relation=r WHERE queued")
diag "debounced jobs=$slots"
check "eight requests coalesced before promotion" test "$slots" -eq 8
sql cycle "SELECT * FROM sift._test_maint_rel_stats('roll1',true)" >/dev/null || bail "observe"
read -r lsn queued <<<"$(sql cycle "SELECT concat_ws(' ',pg_current_wal_insert_lsn(),enqueued) FROM sift._test_maint_stats()")"
off=$(node_log cycle | wc -l)
sql cycle "SELECT sift._test_maint_enqueue(r,10) FROM targets" >/dev/null || bail "make the cycle due"
drained() { [[ $(sql cycle "SELECT pending FROM sift._test_maint_stats()") == 0 ]]; }
wait_for drained 30 || diag "pending=$(sql cycle 'SELECT job,count(*) FROM sift_internal.maint_queue() GROUP BY job')"
read -r pending extra wal <<<"$(sql cycle "SELECT concat_ws(' ',pending,enqueued-$queued,
 pg_wal_lsn_diff(pg_current_wal_insert_lsn(),'$lsn')) FROM sift._test_maint_stats()")"
read -r claims empty yielded leader <<<"$(node_log cycle | tail -n "+$((off+1))" |
 awk '/sift derived claim=/ {split($0,a,"wal="); w=a[2]+0; n++; z+=w==0; y+=/yielded=1/; b+=w} END{print n+0,z+0,y+0,b+0}')"
diag "pending=$pending new=$extra claims=$claims zero-WAL=$empty yields=$yielded leader=$leader cluster=$wal"
read -r arrivals attempts <<<"$(sql cycle "SELECT concat_ws(' ',enqueued,attempts) FROM sift._test_maint_rel_stats('roll1')")"
diag "watched refresh requests=$arrivals attempts=$attempts"
check "one wake and at most two attempts for the watched rollup" test "$arrivals" -le 1 -a "$attempts" -ge 1 -a "$attempts" -le 2
check "one due cycle drains" test "$pending" -eq 0
check "one fresh slot per target at most" test "$extra" -le 8
check "at most one publish and one cleanup per target" test "$claims" -ge 8 -a "$claims" -le 16
check "no empty refreshes on changed inputs" test "$empty" -eq 0
check "bounded WAL including helpers and commit" test "$wal" -gt 0 -a "$wal" -le 16777216
read -r l0 slab <<<"$(sql cycle "SELECT concat_ws(' ',l0_parts,l0_slabs) FROM sift.status('source_idx')")"
diag "remaining L0=$l0 slabs=$slab"
check "no immutable or staged L0 debt" test "$l0" -eq 0 -a "$slab" -eq 0
read -r settles merged written settle_wal fpi repeat <<<"$(node_log cycle | tail -n "+$((wave_off+1))" | awk '/sift l0 settle part=/ {
 for (f = 1; f <= NF; f++) { split($f, kv, "="); v[kv[1]] = kv[2] }
 n++; m += v["merged"]; o += v["written"]; w += v["wal"]; p += v["fpi"]; seen[v["part"]]++; if (seen[v["part"]] > 1) r++ }
 END {print n+0, m+0, o+0, w+0, p+0, r+0}')"
diag "settles=$settles merged=$merged written=$written wal=$settle_wal fpi=$fpi"
check "at most one idle settle per partition" test "$repeat" -eq 0
check "settle WAL within the merged level 0 bytes plus page overhead" test "$settle_wal" -le $((merged + fpi * 8192))
check "eight published manifests" test "$(sql cycle "SELECT count(*) FROM initial i CROSS JOIN LATERAL
 sift._test_f2_meta(r) m WHERE m.manifest_version>i.manifest_version")" = 8
check "all derived files check clean" test "$(sql cycle "SELECT count(*) FROM targets CROSS JOIN LATERAL sift.check(r,true)")" = 0
q="SELECT member_id,sum(val),count(*) FROM samples GROUP BY member_id ORDER BY member_id"
heap=$(sql cycle "SET sift.enable_agg=off; SET sift.enable_scan=off" "$q") || bail "heap result"
result=$(sql cycle "SET sift.agg_force=on" "$q") || bail "aggregate result"
check "exact aggregate after cycle" test "$result" = "$heap"
done
finish
