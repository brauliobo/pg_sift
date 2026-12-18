#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing only'; exit 0; fi
plan 4
node_init compact 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_maintenance_workers = 0"
node_start compact || bail "start failed"
out=$(sql compact <<'SQL'
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_limits='f2_granule_rows=128';
CREATE TABLE links(m int,k int,PRIMARY KEY(m,k));
INSERT INTO links SELECT i,i%8 FROM generate_series(1,512) i;
CREATE TABLE facts AS SELECT i%512+1 m,date '2025-01-01'+i%31 AS day,i%17 x FROM generate_series(1,16384) i;
VACUUM (FREEZE,ANALYZE) facts,links;
CREATE INDEX base ON facts USING sift_col(m,day,x) WITH(key_order='m,day',track_changes='ctid',preagg='off');
CREATE INDEX rollup ON facts USING sift_scope(m,day) WITH(pairs='links(m,k)',measures='x',refresh='manual');
INSERT INTO facts SELECT i,date '2025-01-16',1 FROM generate_series(1,512) i;
SELECT bool_or(sift._test_f2_slab_flush('base',part_id,key_lo)) FROM sift._test_f2_partitions('base') WHERE has_slab;
SELECT status FROM sift.maintain('rollup') \g /dev/null
SELECT 'before',count(*),sum(x) FROM facts WHERE m IN (SELECT m FROM links WHERE k=1);
SELECT 'merged',sift.merge('base',true)>0;
SELECT * FROM sift._test_f2_scope_refresh_stats(true) \g /dev/null
SELECT * FROM sift._test_f2_scope_build_stats(true) \g /dev/null
SELECT * FROM sift._test_mem_highwater(true) \g /dev/null
SELECT status FROM sift.maintain('rollup') \g /dev/null
SELECT 'work',full_builds,granules,(SELECT coalesce(sum(begins),0) FROM sift._test_mem_highwater()
 WHERE scope='scope pair map'),rebuild_reason FROM sift._test_f2_scope_refresh_stats(false),sift._test_f2_scope_build_stats(false);
SELECT 'after',count(*),sum(x) FROM facts WHERE m IN (SELECT m FROM links WHERE k=1);
SET sift.enable_agg=off;
SET sift.enable_scan=off;
SELECT 'heap',count(*),sum(x) FROM facts WHERE m IN (SELECT m FROM links WHERE k=1);
SELECT 'errors',count(*) FROM sift.check('rollup',true);
SQL
) || bail "merge failed"
while read -r line; do diag "$line"; done <<<"$out"
check "the merge replaced stored inputs" grep -Fxq 'merged|t' <<<"$out"
check "reordering covered rows replays the merged part at most once" awk -F'|' '
 $1 == "work" {ok = $2 <= 1 && $3 <= 132 && $4 <= 1} END {exit !ok}' <<<"$out"
check "reordering preserves the group total" awk -F'|' '
 /^(before|after|heap)\|/ {n++; totals[$2,$3]++} END {exit !(n==3 && length(totals)==1)}' <<<"$out"
check "the merged scope verifies" grep -Fxq 'errors|0' <<<"$out"
finish
