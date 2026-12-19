#!/usr/bin/env bash
# A manual direct-pair scope chooses between ranged reconcile and full rebuild by computed cost:
# - a large pair replacement at 1 MB maintenance_work_mem chooses a full rebuild instead of a
#   multi-step ranged drain, keeping steps and granule decodes bounded;
# - a small pair replacement at 1 MB still reconciles without a full rebuild;
# - a full replacement that fits in one step at the default maintenance_work_mem still reconciles.
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing only'; exit 0; fi
. "${SIFT_REPO:?}/test/t/lib/scope_delta.bash"
plan 6
node_init reccost 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start reccost || bail "start failed"
out=$({ scope_batch_sql; cat <<'SQL'
CREATE FUNCTION pg_temp.drain(tag text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE s record; steps int:=0;
BEGIN
 PERFORM sift._test_f2_slab_flush('base',part_id,key_lo) FROM sift._test_f2_partitions('base') WHERE has_slab;
 PERFORM sift._test_f2_scope_build_stats(true);
 PERFORM sift._test_f2_scope_refresh_stats(true);
 PERFORM sift._test_mem_highwater(true);
 LOOP
  SELECT * INTO s FROM pg_temp.step('rollup',10,0);
  steps:=steps+1;
  EXIT WHEN NOT s.more OR steps=40;
 END LOOP;
 RETURN (SELECT concat_ws('|',tag,r.full_builds,r.rebuild_reason,steps,s.busy OR s.more,b.granules,
   (SELECT coalesce(bool_and(peak<=budget),true)
    FROM sift._test_mem_highwater() WHERE scope='scope_refresh' AND begins>0))
  FROM sift._test_f2_scope_refresh_stats(false) r, sift._test_f2_scope_build_stats(false) b);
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
-- 16384 fact rows across 8192 members (128 granules at f2_granule_rows=128)
SET sift.test_limits='f2_granule_rows=128';
INSERT INTO facts SELECT (i-1)%8192+1,date '2025-02-01'+i%7,i%5,'v'||i%250,'v'||i%10,'v'||i%8,i%17,i%19,jsonb_build_object('p',i%7,'q',i%9)
 FROM generate_series(8193,16384) i;
TRUNCATE links;
INSERT INTO links SELECT m,(m+g)%16,true FROM generate_series(1,8192) m,generate_series(0,3) g;
SELECT pg_temp.drain('settled');

-- 1. Large replacement (all 8192 members) at 1 MB: must choose full rebuild, bounded steps & granules
TRUNCATE links;
INSERT INTO links SELECT m,(m+g)%16,true FROM generate_series(1,8192) m,generate_series(0,3) g WHERE (m+g)%16>=8;
INSERT INTO links SELECT m,16+(m+g)%16,true FROM generate_series(1,8192) m,generate_series(0,3) g;
SET maintenance_work_mem='1MB';
SELECT pg_temp.drain('large_1mb');
SELECT 'parity_large_1mb',pg_temp.parity(),(SELECT count(*) FROM sift.check('rollup',true));

-- 2. Small replacement (64 members) at 1 MB: must still reconcile without a full rebuild
TRUNCATE links;
INSERT INTO links SELECT m,(m+g)%16,true FROM generate_series(1,8192) m,generate_series(0,3) g WHERE (m+g)%16>=8 AND m>64;
INSERT INTO links SELECT m,16+(m+g)%16,true FROM generate_series(1,8192) m,generate_series(0,3) g WHERE m>64;
INSERT INTO links SELECT m,(m+g)%16,true FROM generate_series(1,64) m,generate_series(0,3) g;
SELECT pg_temp.drain('small_1mb');
SELECT 'parity_small_1mb',pg_temp.parity(),(SELECT count(*) FROM sift.check('rollup',true));

-- 3. Large replacement (all 8192 members) at default maintenance_work_mem: fits in one step, reconciles
RESET maintenance_work_mem;
TRUNCATE links;
INSERT INTO links SELECT m,(m+g)%16,true FROM generate_series(1,8192) m,generate_series(0,3) g;
SELECT pg_temp.drain('large_default');
SELECT 'parity_large_default',pg_temp.parity(),(SELECT count(*) FROM sift.check('rollup',true));
SQL
} | sql reccost) || bail "cost test failed"
while read -r line; do diag "$line"; done <<<"$out"
# drain row: tag|full_builds|rebuild_reason|steps|work_left|granules|mem_ok
check "large replacement at 1 MB chooses full rebuild in bounded steps and granules" awk -F'|' '
 $1=="large_1mb" {ok=($2==1 && $3=="reconcile_cost" && $4<=4 && $5=="f" && $6<=256 && $7=="t")} END {exit !ok}' <<<"$out"
check "large replacement at 1 MB has exact parity and clean check" grep -qx 'parity_large_1mb|0|0' <<<"$out"
check "small replacement at 1 MB reconciles without a full rebuild and decodes few granules" awk -F'|' '
 $1=="small_1mb" {ok=($2==0 && $4<=3 && $5=="f" && $6<=256)} END {exit !ok}' <<<"$out"
check "small replacement at 1 MB has exact parity and clean check" grep -qx 'parity_small_1mb|0|0' <<<"$out"
check "large replacement at default maintenance_work_mem reconciles without a full rebuild" awk -F'|' '
 $1=="large_default" {ok=($2==0 && $4<=3 && $5=="f" && $6<=256)} END {exit !ok}' <<<"$out"
check "large replacement at default maintenance_work_mem has exact parity and clean check" grep -qx 'parity_large_default|0|0' <<<"$out"
finish
