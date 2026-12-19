#!/usr/bin/env bash
# Six small batches into a scope summary over a direct pair index: each publication writes only what it changed plus the live
# bytes of the backing parts it left sparse, so the batches together stay within 768 KiB of WAL, every following unchanged poll
# writes nothing, a snapshot held across two batches keeps its answer, and once it ends the allocated bytes stay within twice
# the bytes of the reachable parts
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing only'; exit 0; fi
. "${SIFT_REPO:?}/test/t/lib/scope_delta.bash"
plan 6
node_init series 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start series || bail "start failed"
{ scope_batch_sql; echo "SELECT pg_temp.work('built');"; } | sql series >/dev/null || bail "setup failed"
# batches FIRST LAST: one 128-row batch, its maintenance and an unchanged poll each, as
# tag|WAL bytes|steps|work left|allocated bytes|reachable parts|their bytes
batches() {
	{ scope_step_sql; cat <<SQL
SET sift.test_limits='f2_granule_rows=128,rowbuf_rows=1024';
CREATE FUNCTION pg_temp.work(tag text) RETURNS text LANGUAGE plpgsql AS \$\$
DECLARE s record; steps int:=0; wal bigint:=0;
BEGIN
 PERFORM sift._test_f2_slab_flush('base',part_id,key_lo) FROM sift._test_f2_partitions('base') WHERE has_slab;
 LOOP
  SELECT * INTO s FROM pg_temp.step('rollup',10,0);
  steps:=steps+1;
  wal:=wal+s.wal_bytes;
  EXIT WHEN NOT s.more OR steps=5;
 END LOOP;
 RETURN concat_ws('|',tag,wal,steps,s.busy OR s.more,pg_relation_size('rollup'),
  (SELECT concat_ws('|',count(*),sum(bytes)) FROM sift.parts('rollup')));
END \$\$;
SELECT format('INSERT INTO facts SELECT i%%8192+1,date ''2025-01-01''+i%%31,i%%5,''v''||i%%250,
 ''v''||i%%10,''v''||i%%8,i%%17,i%%19,jsonb_build_object(''p'',i%%7,''q'',i%%9)
 FROM generate_series(%s,%s) i',8192+j*128,8192+j*128+127),
 format('SELECT pg_temp.work(''batch%s'')',j),format('SELECT pg_temp.work(''poll%s'')',j)
 FROM generate_series($1,$2) j \gexec
SQL
	} | sql series
}
total="SELECT k,sum(x),count(*) FROM facts JOIN links USING (m) WHERE active GROUP BY k"
digest="SELECT md5(string_agg(concat_ws(',',k,sum,count),';' ORDER BY k)) FROM ($total) t"
sess_open series held
sess_say held "BEGIN ISOLATION LEVEL REPEATABLE READ; SET sift.test_limits='f2_granule_rows=128,rowbuf_rows=1024';"
sess_say held "SELECT 'held',($digest);"
out=$(batches 0 1) || bail "batch maintenance failed"
sess_say held "SELECT 'held',($digest); COMMIT;"
sess_close held
out+=$'\n'$(batches 2 5) || bail "batch maintenance failed"
out+=$'\n'$(sql series "SELECT 'verified',count(*) FROM sift.check('rollup',true)")
held=$(cat "$(dir series)/held.out")
while read -r line; do diag "$line"; done <<<"$out"$'\n'"$held"
check "six publications and polls together write at most 768 KiB WAL" awk -F'|' '
 /^(batch|poll)/ {n++; wal+=$2} END {exit !(n==12 && wal<=786432)}' <<<"$out"
check "settled batches need no idle WAL" awk -F'|' '
 /^poll/ && $2==0 && $3==1 && $4=="f" {n++} END {exit n!=6}' <<<"$out"
check "once no snapshot holds old parts the summary allocates at most twice its reachable bytes" awk -F'|' '
 /^poll[345][|]/ && $7>0 && $5<=2*$7 {n++} END {exit n!=3}' <<<"$out"
check "a snapshot held across two batches keeps its answer" awk -F'|' '/^held/ {h[n++]=$2} END {exit !(n==2 && h[0]==h[1])}' \
	<<<"$held"
check "the appended scope verifies" grep -Fxq 'verified|0' <<<"$out"
crash series
node_start series || bail "restart failed"
check "the scope verifies after crash recovery and matches plain PostgreSQL" grep -Fxq 'recovered|0|t' <<<"$(sql series "
 SET sift.test_limits='f2_granule_rows=128,rowbuf_rows=1024';
 CREATE TEMP TABLE got AS $digest;
 SET sift.enable_agg=off; SET sift.enable_scan=off;
 SELECT 'recovered',(SELECT count(*) FROM sift.check('rollup',true)),(SELECT md5 FROM got)=($digest)")"
finish
