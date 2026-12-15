#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
. "${SIFT_REPO:?}/test/t/lib/exec_late_fixture.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and pg_sift_test'
	exit 0
fi

done_testing
node_init late 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
max_worker_processes = 8
max_parallel_workers = 4
max_parallel_workers_per_gather = 2
sift.async_maintenance = off
sift.test_limits = 'f2_granule_rows=2048'
statement_timeout = '60s'"
node_start late || bail "start failed"
exec_late_setup_fixture late

# 1. Residual WHERE rejects all granules: 0 payload granule decodes, 0 payload col fills (serial + parallel)
for par in false true; do
	out=$(sql late <<SQL
SELECT public.exec_late_check_parity(\$\$
	SELECT category_id, count(*), max(payload), sum(value_num)
	FROM facts
	WHERE (amount + category_id) = -1
	GROUP BY category_id
\$\$, $par);
SQL
	) || bail "rejected granules parity ($par)"
	check "rejected granules parity (par=$par)" test "$out" = OK

	stats=$(sql late <<SQL
SET sift.enable_agg = on;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET jit = off;
SET sift.parallel_scan = $([ "$par" = true ] && echo on || echo off);
SET max_parallel_workers_per_gather = $([ "$par" = true ] && echo 2 || echo 0);
SELECT sift._test_f2_exec_late_stats(true) \g /dev/null
SELECT category_id, count(*), max(payload), sum(value_num)
FROM facts
WHERE (amount + category_id) = -1
GROUP BY category_id \g /dev/null
SELECT payload_granule_decodes, payload_col_fills, rejected_granules_skipped
FROM sift._test_f2_exec_late_stats(false);
SQL
	) || bail "rejected granules stats ($par)"
	IFS='|' read -r p_dec p_fill rej <<< "$stats"
	check "rejected granules: 0 payload decodes (par=$par, got $p_dec)" test "$p_dec" -eq 0
	check "rejected granules: 0 payload col fills (par=$par, got $p_fill)" test "$p_fill" -eq 0
	check "rejected granules: skipped > 0 (par=$par, got $rej)" test "$rej" -gt 0
done

# 2. Selective residual WHERE + FILTER-gated payload arg
for par in false true; do
	out=$(sql late <<SQL
SELECT public.exec_late_check_parity(\$\$
	SELECT category_id, count(*),
		sum(amount) FILTER (WHERE flag_a = 1),
		max(payload) FILTER (WHERE flag_a = 1)
	FROM facts
	WHERE (amount + category_id) >= 0
	GROUP BY category_id
\$\$, $par);
SQL
	) || bail "filter-gated parity ($par)"
	check "filter-gated payload parity (par=$par)" test "$out" = OK

	fskips=$(sql late <<SQL
SET sift.enable_agg = on;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET jit = off;
SET sift.parallel_scan = $([ "$par" = true ] && echo on || echo off);
SET max_parallel_workers_per_gather = $([ "$par" = true ] && echo 2 || echo 0);
SELECT sift._test_f2_exec_late_stats(true) \g /dev/null
SELECT category_id, count(*),
	sum(amount) FILTER (WHERE flag_a = 1),
	max(payload) FILTER (WHERE flag_a = 1)
FROM facts
WHERE (amount + category_id) >= 0
GROUP BY category_id \g /dev/null
SELECT filter_gated_skips FROM sift._test_f2_exec_late_stats(false);
SQL
	) || bail "filter-gated stats ($par)"
	check "filter-gated skips > 0 (par=$par, got $fskips)" test "$fskips" -gt 0
done

# 3. Star join + residual WHERE + wide payload parity
for par in false true; do
	out=$(sql late <<SQL
SELECT public.exec_late_check_parity(\$\$
	SELECT d.region, count(*), sum(f.amount), max(f.payload)
	FROM facts f
	JOIN dim_a d ON d.tenant_id = f.tenant_id
	WHERE (f.amount + f.category_id) < 25
	GROUP BY d.region
\$\$, $par);
SQL
	) || bail "star join parity ($par)"
	check "star join qual-first parity (par=$par)" test "$out" = OK
done

# 4. PG error reachability: bad-cast row filtered by residual WHERE or FILTER does not raise; surviving row raises
out=$(sql late <<'SQL'
SELECT public.exec_late_check_parity($$
	SELECT category_id, count(*), sum((metrics->>'bad')::int4)
	FROM facts
	WHERE (id + category_id) <> 208
	GROUP BY category_id
$$, false);
SQL
) || bail "raising filtered by WHERE failed"
check "bad cast filtered by residual WHERE does not raise" test "$out" = OK

out=$(sql late <<'SQL'
SELECT public.exec_late_check_parity($$
	SELECT category_id, count(*), sum((metrics->>'bad')::int4) FILTER (WHERE id <> 200)
	FROM facts
	GROUP BY category_id
$$, false);
SQL
) || bail "raising filtered by FILTER failed"
check "bad cast gated by FILTER does not raise" test "$out" = OK

err=$(sql late <<'SQL' 2>&1 || true
SET sift.enable_agg = on;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT sum((metrics->>'bad')::int4) FROM facts WHERE id = 200;
SQL
)
check "surviving bad cast raises PG invalid input syntax error" grep -qi "invalid input syntax" <<< "$err"
