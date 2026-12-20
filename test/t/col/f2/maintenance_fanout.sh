#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/lifecycle.bash"

lifecycle_start "sift.async_maintenance = on"
fixture
claims=$(sql life <<'SQL'
SET sift.async_maintenance = off;
CREATE INDEX by_entity ON facts USING sift_preagg(entity_id) INCLUDE(v)
	WITH (base='facts_col', granularity='part', refresh='async', refresh_delay=0);
CREATE INDEX by_tag ON facts USING sift_preagg(tag) INCLUDE(v)
	WITH (base='facts_col', granularity='part', refresh='async', refresh_delay=0);
SELECT sift._test_maint_workers_hold(64) > 0;
SELECT request_keys FROM sift._test_derived_requests() \gset
SET sift.async_maintenance = on;
INSERT INTO facts SELECT p * 4096 + i, i % 128, i, i % 8 FROM generate_series(0,3) p, generate_series(2048,4095) i;
SELECT request_keys - :request_keys FROM sift._test_derived_requests();
SELECT count(*), count(DISTINCT relation) FROM sift_internal.maint_queue() WHERE job='derived_refresh';
SELECT sift._test_maint_workers_hold(0) \g /dev/null
SQL
) || bail "fanout"
check "one request for four ranges queues each dependent once" test "$claims" = $'t\n1\n2|2'
drained() {
	[[ $(sql life "SELECT count(*) FROM sift_internal.maint_queue() WHERE job='derived_refresh'") == 0 ]]
}
check "all refreshes drain" wait_for drained 15
check "both summaries are consistent" test "$(sql life "SELECT count(*) FROM sift.check('by_entity')
	UNION ALL SELECT count(*) FROM sift.check('by_tag')")" = $'0\n0'
for key in entity_id tag; do
	result=$(sql life <<SQL
\i $SIFT_REPO/test/common/sql/col/f2/derived.sql
SET sift.agg_force=on;
SELECT pg_temp.derived_same('SELECT $key,sum(v) FROM facts GROUP BY $key'),
	pg_temp.derived_plan('SELECT $key,sum(v) FROM facts GROUP BY $key')->>'Derived Index';
SQL
)
	check "$key exact summary (got: $result)" test "$result" = "t|by_${key%_id}"
done
finish
