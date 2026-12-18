#!/usr/bin/env bash
# Preagg capability bits (46 & 47) under sift.format_write_ceiling = 2.3 and 2.4:
#   - Inline, buffered, derived, and truly-streamed (UNIQUE > 512 KiB SEC_GRANULES)
#     writers must all publish bit 47 iff decoded PAG2 version >= 5 and bit 46 iff
#     decoded PAG2 version >= 8, under both ceiling 2.3 and ceiling 2.4.
#   - Under ceiling 2.3, relation minor stays 2.3 and part hdr_version stays 3.
#   - Under ceiling 2.4, relation minor is 2.4 and part hdr_version is 4.
((BASH_VERSINFO[0] >= 4)) || { echo 'needs bash 4+ (brew install bash)' >&2; exit 1; }
. "${SIFT_REPO:?}/test/t/lib/common.bash"

[[ -n ${SIFT_TESTING:-} ]] || { echo '1..0 # SKIP needs pg_sift_test'; exit 0; }

plan 16
p=pcaps_p

node_init "$p" 1 "autovacuum = off
shared_preload_libraries = 'pg_sift'
sift.async_maintenance = off
sift.backend_cache_kb = 0
sift.format_write_ceiling = '2.3'
sift.test_create_format1 = off"
node_start "$p" || bail "start primary"
LOG=$(dir "$p")/postgres.log

check "cluster starts with format_write_ceiling = 2.3" \
	test "$(sql "$p" "SHOW sift.format_write_ceiling")" = "2.3"

sql "$p" <<'SQL' >/dev/null || bail "setup"
CREATE EXTENSION pg_sift_test CASCADE;

CREATE FUNCTION public.meta_caps(regclass, OUT major int, OUT minor int, OUT compat int8, OUT ro_compat int8)
RETURNS record AS '$libdir/pg_sift', 'sift_test_f2_meta_caps' LANGUAGE C STRICT;

CREATE FUNCTION public.part_meta(regclass)
RETURNS TABLE(
	part_gen int8, hdr_version int4, section_flags int4, variant_exact_mask int8,
	dv_nrows int8, dv_time_min int8, dv_time_max int8, exc_valid_count int4, exc_total_count int4
) AS '$libdir/pg_sift', 'sift_test_f23_part_meta' LANGUAGE C STRICT;

CREATE FUNCTION public.verify_index(rel regclass, expect_minor int, expect_pag int, expect_hdr int)
RETURNS text LANGUAGE sql AS $$
	WITH c AS (SELECT * FROM public.meta_caps(rel)),
	     p AS (SELECT max(version) AS pag_ver, coalesce(sum(soa_bytes), 0) > 0 AS has_soa
	           FROM sift._test_f2_preagg_soa_info(rel)),
	     m AS (SELECT max(hdr_version) AS hdr_ver FROM public.part_meta(rel))
	SELECT format('minor=%s pag=%s soa=%s b46=%s b47=%s hdr=%s chk=%s ok=%s',
		c.minor, p.pag_ver, p.has_soa,
		(c.compat & (1::int8 << 46)) <> 0,
		(c.compat & (1::int8 << 47)) <> 0,
		coalesce(m.hdr_ver, expect_hdr),
		(SELECT count(*) FROM sift.check(rel, true)),
		(c.minor = expect_minor
		 AND p.pag_ver = expect_pag
		 AND p.has_soa = (expect_pag >= 8)
		 AND ((c.compat & (1::int8 << 46)) <> 0) = (expect_pag >= 8)
		 AND ((c.compat & (1::int8 << 47)) <> 0) = (expect_pag >= 5)
		 AND coalesce(m.hdr_ver, expect_hdr) = expect_hdr
		 AND (SELECT count(*) FROM sift.check(rel, true)) = 0))
	FROM c, p, m;
$$;

CREATE TABLE t_tiny (id int NOT NULL, entity_id int NOT NULL, cat_id int NOT NULL, metric int NOT NULL);
INSERT INTO t_tiny SELECT i, 1, i % 4, i * 10 FROM generate_series(1, 20) i;

CREATE TABLE t_v5 (id int NOT NULL, entity_id int NOT NULL, cat_id int NOT NULL, metric int NOT NULL);
INSERT INTO t_v5 SELECT i, (i - 1) / 64, i % 4, (i * 17) % 1000 FROM generate_series(1, 640) i;

CREATE TABLE t_v8 (id int NOT NULL, entity_id int NOT NULL, cat_id int NOT NULL, metric int NOT NULL);
INSERT INTO t_v8 SELECT i, (i - 1) / 64, (i * 13) % 64, (i * 17) % 1000 FROM generate_series(1, 3200) i;

CREATE TABLE t_stream_v8 (id int NOT NULL, entity_id int NOT NULL, cat_id int NOT NULL, metric int NOT NULL, payload text NOT NULL);
INSERT INTO t_stream_v8
SELECT i, (i - 1) / 64, (i * 13) % 64, (i * 17) % 1000, repeat(md5(i::text), 4)
FROM generate_series(1, 20000) i;

CREATE TABLE t_stream_v5 (id int NOT NULL, entity_id int NOT NULL, cat_id int NOT NULL, metric int NOT NULL, payload text NOT NULL);
INSERT INTO t_stream_v5
SELECT i, (i - 1) / 64, i % 4, (i * 17) % 1000, repeat(md5(i::text), 4)
FROM generate_series(1, 20000) i;

-- Build under format_write_ceiling = 2.3
SET sift.test_limits = 'f2_granule_rows=64';
CREATE INDEX c23_inline_v5 ON t_tiny USING sift_col (entity_id, cat_id, metric)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');
CREATE INDEX c23_buf_v5 ON t_v5 USING sift_col (entity_id, cat_id, metric)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');
CREATE UNIQUE INDEX c23_buf_v8 ON t_v8 USING sift_col (id) INCLUDE (entity_id, cat_id, metric)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');
CREATE UNIQUE INDEX c23_stream_v8 ON t_stream_v8 USING sift_col (id) INCLUDE (entity_id, cat_id, metric, payload)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');
CREATE UNIQUE INDEX c23_stream_v5 ON t_stream_v5 USING sift_col (id) INCLUDE (entity_id, cat_id, metric, payload)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');
CREATE INDEX c23_der_v5 ON t_v5 USING sift_preagg (entity_id, cat_id)
WITH (base = 'c23_buf_v5', measures = 'sum(metric)', granularity = 'granule');
RESET sift.test_limits;
SQL

for spec in \
	"c23_inline_v5 3 5 3" \
	"c23_buf_v5 3 5 3" \
	"c23_buf_v8 3 8 3" \
	"c23_stream_v8 3 8 3" \
	"c23_stream_v5 3 5 3" \
	"c23_der_v5 3 5 3"
do
	set -- $spec
	out=$(sql "$p" "SELECT public.verify_index('$1', $2, $3, $4)")
	check "ceiling 2.3 $1 ($out)" test "${out##*ok=}" = "t"
done

# Raise ceiling to 2.4 and verify fresh builds across all paths
sql "$p" "ALTER SYSTEM SET sift.format_write_ceiling = '2.4'" "SELECT pg_reload_conf()" >/dev/null || bail "reload 2.4"
wait_for "[[ \$(sql $p 'SHOW sift.format_write_ceiling') == 2.4 ]]" 10 || bail "ceiling did not reload"
check "cluster reloaded format_write_ceiling = 2.4" \
	test "$(sql "$p" "SHOW sift.format_write_ceiling")" = "2.4"

sql "$p" <<'SQL' >/dev/null || bail "setup 2.4"
SET sift.test_limits = 'f2_granule_rows=64';
CREATE INDEX c24_inline_v5 ON t_tiny USING sift_col (entity_id, cat_id, metric)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');
CREATE INDEX c24_buf_v5 ON t_v5 USING sift_col (entity_id, cat_id, metric)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');
CREATE UNIQUE INDEX c24_buf_v8 ON t_v8 USING sift_col (id) INCLUDE (entity_id, cat_id, metric)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');
CREATE UNIQUE INDEX c24_stream_v8 ON t_stream_v8 USING sift_col (id) INCLUDE (entity_id, cat_id, metric, payload)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');
CREATE UNIQUE INDEX c24_stream_v5 ON t_stream_v5 USING sift_col (id) INCLUDE (entity_id, cat_id, metric, payload)
WITH (key_order = 'entity_id', preagg = 'cube(entity_id, cat_id: metric)');
CREATE INDEX c24_der_v5 ON t_v5 USING sift_preagg (entity_id, cat_id)
WITH (base = 'c24_buf_v5', measures = 'sum(metric)', granularity = 'granule');
RESET sift.test_limits;
SQL

for spec in \
	"c24_inline_v5 4 5 4" \
	"c24_buf_v5 4 5 4" \
	"c24_buf_v8 4 8 4" \
	"c24_stream_v8 4 8 4" \
	"c24_stream_v5 4 5 4" \
	"c24_der_v5 4 5 4"
do
	set -- $spec
	out=$(sql "$p" "SELECT public.verify_index('$1', $2, $3, $4)")
	check "ceiling 2.4 $1 ($out)" test "${out##*ok=}" = "t"
done

want=$(sql "$p" "SET sift.enable_agg = off; SET sift.enable_col_scan = off; SET sift.enable_scan = off;
	SELECT entity_id, cat_id, sum(metric) FROM t_stream_v8 WHERE entity_id BETWEEN 10 AND 15 GROUP BY 1, 2 ORDER BY 1, 2")
got=$(sql "$p" "SELECT entity_id, cat_id, sum(metric) FROM t_stream_v8 WHERE entity_id BETWEEN 10 AND 15 GROUP BY 1, 2 ORDER BY 1, 2")
check "streamed v8 query parity matches heap" test "$got" = "$want"
check "zero quarantine rows and no server crash" \
	test "$(sql "$p" "SELECT count(*) FROM sift.quarantine")" = "0" -a "$(grep -c 'INVARIANT\|terminated by signal' "$LOG")" = "0"

finish
