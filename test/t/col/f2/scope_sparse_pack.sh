#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
if [[ ${SIFT_FORMAT:-2} == 1 ]]; then echo '1..0 # SKIP Format 2 only'; exit 0; fi
plan 1
node_init sp 0 "autovacuum = off
sift.async_maintenance = off
min_parallel_table_scan_size = 0
max_parallel_workers = 2
max_parallel_maintenance_workers = 2
maintenance_work_mem = '64MB'"
node_start sp || bail "start failed"
sql sp <<'SQL' || bail "setup failed"
CREATE EXTENSION pg_sift CASCADE;
CREATE TABLE links(member_id int,group_id int,PRIMARY KEY(member_id,group_id));
INSERT INTO links SELECT m,(m*31)%2048 FROM generate_series(0,4095)m;
CREATE TABLE facts WITH (parallel_workers=2) AS
SELECT i id,i%4096 member_id,date '2024-01-01'+(i*7)%365 stamp,i%17 kind,i%101 val FROM generate_series(1,65536)i;
VACUUM (FREEZE,ANALYZE) facts,links;
SET max_parallel_maintenance_workers=0;
CREATE INDEX facts_col ON facts USING sift_col(id,member_id,stamp,kind,val)
 WITH(key_order='member_id,stamp',preagg='off',track_changes='ctid');
RESET max_parallel_maintenance_workers;
CREATE INDEX facts_scope ON facts USING sift_scope(member_id,stamp)
 WITH(base='facts_col',pairs='links(member_id,group_id)',measures='val',dims='kind',refresh='manual');
SQL
sizes=$(sql sp "SELECT pg_relation_size('facts_col'),pg_relation_size('facts_scope'),bytes
	FROM sift.scope_stats('facts_scope')") || bail "scope sizes unavailable"
IFS='|' read -r base idx packed <<<"$sizes"
diag "scope=$idx packed=$packed base=$base"
check "packed summary stays within eleven base images for one group per member" test "$packed" -le "$((11*base))"
finish
