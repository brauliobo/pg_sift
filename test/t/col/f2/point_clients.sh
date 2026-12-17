#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
plan 3
node_init clients 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
sift.test_create_format1 = off
sift.async_maintenance = on
sift.max_maint_workers = 2
sift.maintenance_naptime = 200"
node_start clients || bail "start"
sql clients "CREATE EXTENSION pg_sift" \
	"CREATE TABLE events(id int PRIMARY KEY, counter_a int NOT NULL)" \
	"INSERT INTO events SELECT i,i FROM generate_series(1,50000) i" \
	"CREATE INDEX events_col ON events USING sift_col(id,counter_a) WITH (key_order='id',track_changes='id',preagg='off')" \
	"VACUUM (FREEZE, ANALYZE) events" >/dev/null || bail "setup"
d=$(dir clients)
cat >"$d/write.sql" <<'SQL'
\set id :client_id * 1000 + random(1,1000)
UPDATE events SET counter_a=counter_a+1 WHERE id=:id;
SQL
pgbench_bg clients 50 6 -f "$d/write.sql"
while kill -0 "$PGBENCH_PID" 2>/dev/null; do
	sql clients "SELECT (extract(epoch FROM statement_timestamp())*1000)::bigint,
		count(*),string_agg(pid::text || '/' || extract(epoch FROM query_start), ',')
		FILTER (WHERE wait_event_type='LWLock' AND lower(wait_event)='extension')
		FROM pg_stat_activity WHERE application_name='pgbench'" || bail "sampling"
done >"$d/samples"
wait "$PGBENCH_PID" || bail "$(tail "$d/pgbench.log")"
tps=$(awk '/^tps =/{print int($3)}' "$d/pgbench.log")
read -r peak longest < <(awk -F'|' '
	$2>peak {peak=$2}
	{n=split($3,keys,","); for(i=1;i<=n;i++){
		k=keys[i]; if(last[k]!=NR-1 || !(k in start)) start[k]=$1
		last[k]=NR; if($1-start[k]>ms) ms=$1-start[k]
	}}
	END {print peak+0,ms+0}' "$d/samples")
diag "peak clients $peak, longest sampled extension LWLock wait ${longest}ms, $tps TPS"
check "all clients connected" test "$peak" -eq 50
check "no sustained extension LWLock wait" test "$longest" -le 1000
check "point updates sustain 1000 transactions per second" test "$tps" -ge 1000
finish
