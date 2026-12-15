#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"
. "${SIFT_REPO:?}/test/t/lib/exec_late_fixture.bash"

if [[ ${SIFT_FORMAT:-2} == 1 || -z ${SIFT_TESTING:-} ]]; then
	echo '1..0 # SKIP requires Format 2 and pg_sift_test'
	exit 0
fi

done_testing
node_init nested 0 "shared_preload_libraries = 'pg_sift'
autovacuum = off
max_worker_processes = 8
max_parallel_workers = 4
max_parallel_workers_per_gather = 2
sift.async_maintenance = off
sift.test_limits = 'f2_granule_rows=2048'
statement_timeout = '60s'"
node_start nested || bail "start failed"
exec_late_setup_fixture nested

# 1. Exact shredded map member aggregation: 0 parent detoasts, 0 doc rereads, dict key resolution + sparse elem value decodes
for par in false true; do
	out=$(sql nested <<SQL
SELECT public.exec_late_check_parity(\$\$
	SELECT category_id, count(*), sum((metrics->>'k1')::float8)
	FROM facts
	WHERE id BETWEEN 1000 AND 4000
	GROUP BY category_id
\$\$, $par);
SQL
	) || bail "exact shredded map parity ($par)"
	check "exact shredded map member parity (par=$par)" test "$out" = OK

	stats=$(sql nested <<SQL
SET sift.enable_agg = on;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET jit = off;
SET sift.parallel_scan = $([ "$par" = true ] && echo on || echo off);
SET max_parallel_workers_per_gather = $([ "$par" = true ] && echo 2 || echo 0);
SELECT sift._test_f2_exec_late_stats(true) \g /dev/null
SELECT category_id, count(*), sum((metrics->>'k1')::float8)
FROM facts
WHERE id BETWEEN 1000 AND 4000
GROUP BY category_id \g /dev/null
SELECT map_dict_resolutions, map_elem_value_decodes, parent_detoasts, doc_rereads
FROM sift._test_f2_exec_late_stats(false);
SQL
	) || bail "exact shredded map stats ($par)"
	IFS='|' read -r dict_res val_dec detoasts rereads <<< "$stats"
	check "exact shredded: 0 parent detoasts (par=$par, got $detoasts)" test "$detoasts" -eq 0
	check "exact shredded: 0 doc rereads (par=$par, got $rereads)" test "$rereads" -eq 0
	check "exact shredded: dict resolutions > 0 (par=$par, got $dict_res)" test "$dict_res" -gt 0
	check "exact shredded: sparse elem value decodes > 0 (par=$par, got $val_dec)" test "$val_dec" -gt 0
done

# 2. Map key existence (metrics ? 'k2'): 0 parent detoasts, 0 value leaf decodes
out=$(sql nested <<'SQL'
SELECT public.exec_late_check_parity($$
	SELECT category_id, count(*)
	FROM facts
	WHERE id BETWEEN 1000 AND 4000 AND metrics ? 'k2'
	GROUP BY category_id
$$, false);
SQL
) || bail "map key exists parity"
check "map key existence parity" test "$out" = OK

stats=$(sql nested <<'SQL'
SET sift.enable_agg = on;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET jit = off;
SET sift.parallel_scan = off;
SELECT sift._test_f2_exec_late_stats(true) \g /dev/null
SELECT category_id, count(*)
FROM facts
WHERE id BETWEEN 1000 AND 4000 AND metrics ? 'k2'
GROUP BY category_id \g /dev/null
SELECT map_dict_resolutions, map_elem_value_decodes, parent_detoasts
FROM sift._test_f2_exec_late_stats(false);
SQL
) || bail "map key exists stats"
IFS='|' read -r dict_res val_dec detoasts <<< "$stats"
check "map key exists: 0 parent detoasts (got $detoasts)" test "$detoasts" -eq 0
check "map key exists: 0 value leaf decodes (got $val_dec)" test "$val_dec" -eq 0
check "map key exists: dict resolutions > 0 (got $dict_res)" test "$dict_res" -gt 0

# 3. Exceptional docs read by 3 member columns: <= 1 reread per exceptional doc (4 docs -> <= 4 rereads, >= 8 cache hits)
for par in false true; do
	out=$(sql nested <<SQL
SELECT public.exec_late_check_parity(\$\$
	SELECT category_id, count(*),
		sum((metrics->>'k0')::float8) AS s0,
		sum((metrics->>'k1')::float8) AS s1,
		sum((metrics->>'k2')::float8) AS s2
	FROM facts
	WHERE (id + 0) IN (100, 5000, 12000, 30000)
	GROUP BY category_id
\$\$, $par);
SQL
	) || bail "exceptional doc parity ($par)"
	check "exceptional doc 3-member parity (par=$par)" test "$out" = OK

	stats=$(sql nested <<SQL
SET sift.enable_agg = on;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET jit = off;
SET sift.parallel_scan = $([ "$par" = true ] && echo on || echo off);
SET max_parallel_workers_per_gather = $([ "$par" = true ] && echo 2 || echo 0);
SELECT sift._test_f2_exec_late_stats(true) \g /dev/null
SELECT category_id, count(*),
	sum((metrics->>'k0')::float8),
	sum((metrics->>'k1')::float8),
	sum((metrics->>'k2')::float8)
FROM facts
WHERE (id + 0) IN (100, 5000, 12000, 30000)
GROUP BY category_id \g /dev/null
SELECT doc_rereads, doc_reread_cache_hits
FROM sift._test_f2_exec_late_stats(false);
SQL
	) || bail "exceptional doc stats ($par)"
	IFS='|' read -r rereads hits <<< "$stats"
	check "exceptional doc: <= 1 reread per doc (par=$par, got $rereads)" test "$rereads" -gt 0 -a "$rereads" -le 4
	check "exceptional doc: shared reread cache hits >= 8 (par=$par, got $hits)" test "$hits" -ge 8
done

# 4. Unnest array elements + map members (dict key resolution + shared doc reread)
for par in false true; do
	out=$(sql nested <<SQL
SELECT public.exec_late_check_parity(\$\$
	SELECT elem, count(*), sum((f.metrics->>'k1')::float8)
	FROM facts f, LATERAL jsonb_array_elements_text(f.items) AS elem
	WHERE f.id BETWEEN 1000 AND 4000
	GROUP BY elem
\$\$, $par);
SQL
	) || bail "unnest + map member parity ($par)"
	check "unnest + exact shredded map member parity (par=$par)" test "$out" = OK

	stats=$(sql nested <<SQL
SET sift.enable_agg = on;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET jit = off;
SET sift.parallel_scan = $([ "$par" = true ] && echo on || echo off);
SET max_parallel_workers_per_gather = $([ "$par" = true ] && echo 2 || echo 0);
SELECT sift._test_f2_exec_late_stats(true) \g /dev/null
SELECT elem, count(*), sum((f.metrics->>'k1')::float8)
FROM facts f, LATERAL jsonb_array_elements_text(f.items) AS elem
WHERE f.id BETWEEN 1000 AND 4000
GROUP BY elem \g /dev/null
SELECT map_dict_resolutions, parent_detoasts
FROM sift._test_f2_exec_late_stats(false);
SQL
	) || bail "unnest + map member stats ($par)"
	IFS='|' read -r dict_res detoasts <<< "$stats"
	check "unnest + exact shredded map: 0 parent detoasts (par=$par, got $detoasts)" test "$detoasts" -eq 0
	check "unnest + exact shredded map: dict resolutions > 0 (par=$par, got $dict_res)" test "$dict_res" -gt 0
done
