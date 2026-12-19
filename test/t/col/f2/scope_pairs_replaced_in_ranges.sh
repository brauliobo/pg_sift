#!/usr/bin/env bash
# A manual direct-pair scope over 8192 members whose pairs are replaced where the journal cannot name the changes (truncated and
# reseeded onto new keys) while new base rows land in the same step: the refresh reconciles the members in ranges over several
# steps without a full build, inside its memory budget, and every key reads as plain PostgreSQL
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing only'; exit 0; fi
. "${SIFT_REPO:?}/test/t/lib/scope_delta.bash"
plan 4
node_init ranges 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start ranges || bail "start failed"
out=$({ scope_batch_sql; cat <<'SQL'
CREATE FUNCTION pg_temp.drain(tag text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE s record; steps int:=0;
BEGIN
 PERFORM sift._test_f2_slab_flush('base',part_id,key_lo) FROM sift._test_f2_partitions('base') WHERE has_slab;
 PERFORM sift._test_f2_scope_refresh_stats(true);
 PERFORM sift._test_mem_highwater(true);
 LOOP
  SELECT * INTO s FROM pg_temp.step('rollup',10,0);
  steps:=steps+1;
  EXIT WHEN NOT s.more OR steps=40;
 END LOOP;
 RETURN (SELECT concat_ws('|',tag,r.full_builds,steps,s.busy OR s.more,
   (SELECT concat_ws('|',coalesce(bool_and(peak<=budget),true),max(peak),max(budget))
    FROM sift._test_mem_highwater() WHERE scope='scope_refresh' AND begins>0))
  FROM sift._test_f2_scope_refresh_stats(false) r);
END $$;
CREATE FUNCTION pg_temp.parity() RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE d bigint;
BEGIN
 CREATE TEMP TABLE via_scope AS SELECT g,count(*) n,sum(x) sx,sum((scores->>'p')::float8) sp
  FROM generate_series(0,31) g,LATERAL (SELECT f.x,f.scores FROM facts f WHERE f.m IN (SELECT m FROM links WHERE k=g AND active)) t GROUP BY g;
 SET LOCAL sift.enable_agg=off;
 SET LOCAL sift.enable_scan=off;
 CREATE TEMP TABLE via_heap AS SELECT g,count(*) n,sum(x) sx,sum((scores->>'p')::float8) sp
  FROM generate_series(0,31) g,LATERAL (SELECT f.x,f.scores FROM facts f WHERE f.m IN (SELECT m FROM links WHERE k=g AND active)) t GROUP BY g;
 SELECT count(*) INTO d FROM ((TABLE via_scope EXCEPT ALL TABLE via_heap) UNION ALL (TABLE via_heap EXCEPT ALL TABLE via_scope)) x;
 DROP TABLE via_scope,via_heap;
 RETURN d;
END $$;
SET sift.test_limits='f2_granule_rows=128';
INSERT INTO facts SELECT (i-1)%8192+1,date '2025-02-01'+i%7,i%5,'v'||i%250,'v'||i%10,'v'||i%8,i%17,i%19,jsonb_build_object('p',i%7,'q',i%9)
 FROM generate_series(8193,65536) i;
SELECT pg_temp.drain('settled');
TRUNCATE links;
INSERT INTO links SELECT m,(m-1)/512,true FROM generate_series(513,8192) m;
INSERT INTO links SELECT m,16+m%16,true FROM generate_series(1,512) m;
INSERT INTO facts SELECT (i*7)%8192+1,date '2025-02-10'+i%7,i%5,'v'||i%250,'v'||i%10,'v'||i%8,i%17,i%19,jsonb_build_object('p',i%7,'q',i%9)
 FROM generate_series(65537,66560) i;
SET sift.test_limits='f2_granule_rows=128,rowbuf_rows=1024,scope_refresh_members=256';
SET maintenance_work_mem='1MB';
SELECT pg_temp.drain('ranged');
SELECT 'parity',pg_temp.parity(),(SELECT count(*) FROM sift.check('rollup',true));
SQL
} | sql ranges) || bail "pair replacement failed"
while read -r line; do diag "$line"; done <<<"$out"
# drain row: tag|full builds|steps|work left|memory within budget|peak|budget
check "a replacement past the member limit reconciles in several steps without a full build" awk -F'|' '
 $1=="ranged" {ok=($2==0 && $3>=2 && $4=="f")} END {exit !ok}' <<<"$out"
check "every ranged step stays inside its memory budget" awk -F'|' '$1=="ranged" {ok=($5=="t")} END {exit !ok}' <<<"$out"
check "the new and moved keys read as plain PostgreSQL" awk -F'|' '$1=="parity" {ok=($2==0)} END {exit !ok}' <<<"$out"
check "sift.check is clean" awk -F'|' '$1=="parity" {ok=($3==0)} END {exit !ok}' <<<"$out"
finish
