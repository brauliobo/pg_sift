#!/usr/bin/env bash
# tap: pooled
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 5
node_init cache 0 "autovacuum = off"
node_start cache || bail "start failed"
sql cache "CREATE EXTENSION pg_sift" \
	"CREATE TABLE orders (id int PRIMARY KEY, counter_a int)" \
	"CREATE TABLE facts (id int, tenant_id int, counter_a int)" \
	"INSERT INTO facts SELECT g, g % 4, g FROM generate_series(1, 256) g" \
	"CREATE INDEX facts_idx ON facts USING sift_col (tenant_id, counter_a)" \
	"INSERT INTO orders VALUES (1, 0)" >/dev/null || bail "setup failed"

out=$(
	{
		echo "SET work_mem = '1MB'; SET sift.enable_agg = on; SET seq_page_cost = 1000;"
		echo "SELECT sum(counter_a) FROM facts WHERE tenant_id = 0;"
		if [[ -n ${SIFT_TESTING-1} ]]; then
			echo "CREATE FUNCTION pg_temp.callback_count() RETURNS bigint AS 'pg_sift', 'sift_test_xact_dispatches' LANGUAGE C;"
			echo 'SELECT pg_temp.callback_count() AS callback_count \gset'
		fi
		echo "SELECT 'UPDATE orders SET counter_a = counter_a + 1 WHERE id = 1' FROM generate_series(1, 256)"
		echo '\gexec'
		echo "SELECT counter_a FROM orders WHERE id = 1;"
		if [[ -n ${SIFT_TESTING-1} ]]; then
			echo 'SELECT pg_temp.callback_count() = :callback_count AS callbacks_skipped \gset'
		fi
		echo "SELECT sum(counter_a) FROM facts WHERE tenant_id = 0;"
		echo "SELECT coalesce(sum(total_bytes), 0) < 2 * 1024 * 1024 FROM pg_backend_memory_contexts WHERE name LIKE 'sift cache %';"
		if [[ -n ${SIFT_TESTING-1} ]]; then
			echo "SELECT :'callbacks_skipped'::boolean;"
		fi
	} | timeout 3 psql -XAtq -v ON_ERROR_STOP=1 -h "$(node_sock cache)" -p "$(port cache)" -U postgres -d "$(node_db cache)" # timeout-ok: bounds all 256 commits
)
check "plain commits after a column scan complete within the workload budget" test "$(sed -n '2p' <<<"$out")" = 256
check "the cached read survives the plain commits" test "$(sed -n '1p;3p' <<<"$out")" = $'8320\n8320'
check "the backend retains less than two megabytes of cache" test "$(sed -n '4p' <<<"$out")" = t
if [[ -n ${SIFT_TESTING-1} ]]; then
	check "plain heap transactions dispatch no Sift transaction callbacks" test "$(tail -1 <<<"$out")" = t
	out=$(sql cache "CREATE FUNCTION pg_temp.pool_idle() RETURNS boolean AS 'pg_sift', 'sift_test_par_pool_idle' LANGUAGE C" \
		"SELECT pg_temp.pool_idle()")
	check "idle compute helpers exit and are created again on demand" test "$out" = t
else
	skip 2 "callback and pool lifetime probes require the testing library"
fi
sql cache "DROP TABLE orders, facts" "DROP EXTENSION pg_sift" >/dev/null
finish
