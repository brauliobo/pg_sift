#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then echo '1..0 # SKIP Format 2 testing only'; exit 0; fi
plan 4
node_init texts 0 "autovacuum = off
sift.async_maintenance = off
max_parallel_workers_per_gather = 0
max_parallel_maintenance_workers = 0"
node_start texts || bail "start failed"
out=$(sql texts <<'SQL'
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_limits='f2_granule_rows=128';
CREATE TABLE links(m int,k int,PRIMARY KEY(m,k));
INSERT INTO links SELECT m,(m-1)/1024 FROM generate_series(1,16384) m;
CREATE TABLE facts AS
SELECT i m,date '2025-01-01' AS day,i%5 kind,'v'||i%250 a,'v'||i%10 b,'v'||i%8 c,
       i%17 x,i%19 y,jsonb_build_object('p',i%7,'q',i%9) scores
FROM generate_series(1,16384) i;
VACUUM (FREEZE,ANALYZE) facts,links;
CREATE INDEX base ON facts USING sift_col(m,day,kind,a,b,c,x,y,scores)
 WITH(key_order='m,day',paths='scores.* float8',preagg='off',track_changes='ctid');
CREATE INDEX rollup ON facts USING sift_scope(m,day)
 WITH(pairs='links(m,k)',dims='kind,a,b,c',measures='x,y,scores.*: [2, 4]',refresh='manual');
INSERT INTO facts SELECT * FROM facts WHERE m<=1024;
SELECT bool_or(sift._test_f2_slab_flush('base',part_id,key_lo)) FROM sift._test_f2_partitions('base') WHERE has_slab;
CREATE TEMP VIEW work AS
 SELECT max(backend_visits) FILTER (WHERE resource_id='span_index.visits') spans,
        max(backend_visits) FILTER (WHERE resource_id='canon_plan_of.visits') dictionaries
 FROM sift._test_phases() WHERE phase_id='scope.refresh.incremental';
SET sift.agg_force=on;
SELECT spans,dictionaries FROM work \gset
CREATE TEMP TABLE live AS SELECT a,count(*) n,sum(y) s FROM facts WHERE m IN (SELECT m FROM links WHERE k=0) GROUP BY a;
SELECT 'read',spans-:spans,dictionaries-:dictionaries FROM work;
SELECT spans FROM work \gset
SELECT * FROM sift._test_f2_scope_build_stats(true) \g /dev/null
SELECT status FROM sift.maintain('rollup') \g /dev/null
SELECT 'refresh',spans-:spans,b.full,b.granules FROM work,sift._test_f2_scope_build_stats(false) b;
SET sift.agg_force=off;
SET sift.enable_agg=off;
SET sift.enable_scan=off;
CREATE TEMP TABLE expected AS SELECT a,count(*) n,sum(y) s FROM facts WHERE m IN (SELECT m FROM links WHERE k=0) GROUP BY a;
SELECT 'parity',NOT EXISTS(TABLE live EXCEPT ALL TABLE expected) AND NOT EXISTS(TABLE expected EXCEPT ALL TABLE live),
 (SELECT sum(n) FROM live),NOT EXISTS(SELECT FROM sift.check('rollup',true));
SQL
) || bail "text delta failed"
while read -r line; do diag "$line"; done <<<"$out"
IFS='|' read -r _ spans dictionaries < <(grep '^read|' <<<"$out")
IFS='|' read -r _ refresh full granules < <(grep '^refresh|' <<<"$out")
check "pending rows resolve text through one read of the stored dictionary" test "$spans" -le 65536 -a "$dictionaries" = 1
check "refresh reuses the seeded text dictionary" test "$refresh" -le 65536
check "only eight appended granules are folded" test "$full" = 0 -a "$granules" = 8
check "all lagging groups match the heap and the refreshed index verifies" grep -Fxq 'parity|t|2048|t' <<<"$out"
finish
