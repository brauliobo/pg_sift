# Journal-stamped keyed dimension probes (agg/dim_cache.c) are shared across
# backends via shared memory: a second fresh backend reuses the entries warmed
# by the first without repeating B-tree + heap probes, while concurrent writes
# invalidate cleanly without stale or future reads across transactions.
use strict;
use warnings FATAL => 'all';
use FindBin;
use lib "$ENV{SIFT_REPO}/test/t/lib";
use SiftTest;
use PostgreSQL::Test::Cluster;
use Test::More;

my $node = sift_node('primary');
$node->append_conf('postgresql.conf',
	"sift.test_create_format1 = off\nshared_buffers = 64MB\n");
$node->start;
install_sift_test($node, 'shared keyed dim cache across backends');

$node->safe_psql('postgres', q{
	SET client_min_messages = warning;
	SET sift.async_maintenance = off;
	SET max_parallel_maintenance_workers = 0;

	CREATE TABLE dim_entity (
		id int PRIMARY KEY,
		kind text NOT NULL
	);
	INSERT INTO dim_entity
	SELECT i, 'k' || (i % 4)
	FROM generate_series(1, 32) i;

	CREATE TABLE dim_rules (
		id int PRIMARY KEY,
		flags int[],
		kind text NOT NULL,
		tag text NOT NULL,
		code text NOT NULL,
		prio int NOT NULL,
		label text,
		band text,
		pad text NOT NULL
	) WITH (autovacuum_enabled = false);

	INSERT INTO dim_rules
	SELECT
		i + 1,
		NULL::int[],
		'k' || (i % 4),
		't' || ((i / 4) % 32),
		'c' || ((i / 128) % 32),
		1,
		'lbl' || ((i / 4) % 8),
		'bnd' || ((i / 128) % 8),
		repeat('p', 64)
	FROM generate_series(0, 4095) i;

	INSERT INTO dim_rules
	SELECT
		100000 + i,
		NULL::int[],
		'z',
		'tz' || (i % 256),
		'cz' || i,
		1,
		'pad',
		'pad',
		repeat('q', 64)
	FROM generate_series(1, 20000) i;

	CREATE UNIQUE INDEX dim_rules_probe
		ON dim_rules (kind, tag, code, prio);
	CREATE INDEX dim_rules_journal
		ON dim_rules USING sift_col (id) WITH (track_changes = 'id');
	CREATE TABLE dim_rules_link (id int PRIMARY KEY, rule_id int NOT NULL);
	INSERT INTO dim_rules_link VALUES (1, 1);
	CREATE INDEX dim_rules_link_col
		ON dim_rules_link USING sift_col (id, rule_id)
		WITH (connect = 'rule_id -> dim_rules(id)');

	CREATE TABLE facts (
		id int PRIMARY KEY,
		entity_id int NOT NULL,
		event_date date NOT NULL,
		doc jsonb NOT NULL
	) WITH (autovacuum_enabled = false);

	INSERT INTO facts
	SELECT
		i,
		1 + (i % 32),
		date '2025-07-01' + ((i * 5) % 90),
		jsonb_build_object(
			'items',
			jsonb_build_array(
				jsonb_build_object('tag', 't' || (i % 32), 'code', 'c' || ((i * 3) % 32), 'val', (5 + (i % 6))::float8),
				jsonb_build_object('tag', 't' || ((i + 7) % 32), 'code', 'c' || (((i + 5) * 3) % 32), 'val', (4 + ((i + 1) % 7))::float8)
			)
		)
	FROM generate_series(1, 8192) i;

	CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, doc)
		WITH (
			key_order = 'entity_id, event_date',
			paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, val float8}'
		);

	VACUUM (FREEZE, ANALYZE) dim_entity, dim_rules, facts;

	CREATE FUNCTION target_sql() RETURNS text LANGUAGE sql IMMUTABLE AS $fn$
	SELECT $q$
	SELECT r.label, r.band, count(*) AS n, round(avg(i.val)::numeric, 6) AS avg_v
	FROM facts f
	JOIN dim_entity e ON e.id = f.entity_id
	CROSS JOIN LATERAL jsonb_to_recordset(f.doc->'items') AS i(tag text, code text, val float8)
	LEFT JOIN LATERAL (
		SELECT m.label, m.band
		FROM dim_rules m
		WHERE m.kind = e.kind
			AND m.tag = i.tag
			AND m.code = i.code
			AND m.label IS NOT NULL
			AND COALESCE(m.flags, '{}'::int[]) = '{}'::int[]
			AND NOT jsonb_exists(f.doc, 'fixed')
		ORDER BY m.prio
		LIMIT 1
	) r ON true
	WHERE f.event_date >= date '2025-07-01' AND f.event_date < date '2025-09-01'
		AND i.val IS NOT NULL
	GROUP BY r.label, r.band
	ORDER BY r.label NULLS LAST, r.band NULLS LAST
	$q$;
	$fn$;

	CREATE FUNCTION probe_stats(OUT pid int, OUT searches bigint, OUT idx_blks bigint, OUT tbl_blks bigint)
		LANGUAGE plpgsql AS $$
	DECLARE
		idx_oid regclass := 'dim_rules_probe'::regclass;
		tbl_oid regclass := 'dim_rules'::regclass;
		i0 bigint; i1 bigint;
		t0 bigint; t1 bigint;
		j jsonb;
	BEGIN
		pid := pg_backend_pid();
		i0 := pg_stat_get_xact_blocks_fetched(idx_oid);
		t0 := pg_stat_get_xact_blocks_fetched(tbl_oid);
		EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || target_sql() INTO j;
		i1 := pg_stat_get_xact_blocks_fetched(idx_oid);
		t1 := pg_stat_get_xact_blocks_fetched(tbl_oid);
		SELECT COALESCE(sum(COALESCE((n->>'Index Searches')::bigint, (n->>'Actual Loops')::bigint)), 0)
			INTO searches
		FROM jsonb_path_query(j, 'strict $.** ? (@."Index Name" == "dim_rules_probe")') n;
		idx_blks := i1 - i0;
		tbl_blks := t1 - t0;
	END $$;

	CREATE FUNCTION answer(use_sift bool) RETURNS text LANGUAGE plpgsql AS $$
	DECLARE r text;
	BEGIN
		PERFORM set_config('sift.enable_agg', use_sift::text, true);
		PERFORM set_config('sift.enable_scan', use_sift::text, true);
		PERFORM set_config('sift.enable_col_scan', use_sift::text, true);
		EXECUTE 'SELECT string_agg(t::text, '';'' ORDER BY t::text) FROM (' || target_sql() || ') t' INTO r;
		RETURN r;
	END $$;
});

my $setup = q{SET jit = off; SET max_parallel_workers_per_gather = 0; SET work_mem = '32MB'};

sub stats {
	my ($sess) = @_;
	my $row = $sess->query_safe('SELECT pid, searches, idx_blks, tbl_blks FROM probe_stats()');
	return split(/\|/, $row);
}

my $s1 = $node->background_psql('postgres');
$s1->query_safe($setup);

my ($s1_pid, $s1_cold_p, $s1_cold_i, $s1_cold_t) = stats($s1);
cmp_ok($s1_cold_p, '>', 0, "session 1 cold probes ($s1_cold_p > 0)");
cmp_ok($s1_cold_i + $s1_cold_t, '>', 10, "session 1 cold rules blocks ($s1_cold_i idx + $s1_cold_t tbl)");

my (undef, $s1_warm_p, $s1_warm_i, $s1_warm_t) = stats($s1);
is($s1_warm_p, 0, 'session 1 warm hits with 0 index searches');
is($s1_warm_i + $s1_warm_t, 0, 'session 1 warm hits with 0 rules blocks');

my $ref_before = $s1->query_safe('SELECT answer(false)');
is($s1->query_safe('SELECT answer(true)'), $ref_before, 'session 1 parity matches reference');

# Session 2: fresh backend must hit shared keyed dim cache with 0 probes/heap reads
# (at most 1 btree metapage fetch from PG btcostestimate on cold relcache)
my $s2 = $node->background_psql('postgres');
$s2->query_safe($setup);
my ($s2_pid, $s2_p, $s2_i, $s2_t) = stats($s2);
isnt($s2_pid, $s1_pid, "session 2 is a distinct backend ($s2_pid != $s1_pid)");
is($s2_p, 0, "session 2 fresh backend hits shared cache with 0 probes (was $s1_cold_p cold)");
is($s2_t, 0, "session 2 fresh backend reads 0 heap blocks (was $s1_cold_t cold)");
cmp_ok($s2_i, '<=', 1, "session 2 fresh backend reads at most 1 planner metapage block ($s2_i vs $s1_cold_i cold)");
is($s2->query_safe('SELECT answer(true)'), $ref_before, 'session 2 parity matches reference');

# Uncommitted write in another session must not leak into shared cache
my $writer = $node->background_psql('postgres');
$writer->query_safe('BEGIN');
$writer->query_safe("UPDATE dim_rules SET label = 'uncommitted' WHERE id <= 64");
is($s2->query_safe('SELECT answer(true)'), $ref_before, 'uncommitted write is not visible to session 2');
$writer->query_safe('COMMIT');

# Committed write advances journal stamp: session 2 must invalidate and match new reference
my $ref_after = $s2->query_safe('SELECT answer(false)');
isnt($ref_after, $ref_before, 'committed update changed query result');
my (undef, $s2_post_p, $s2_post_i, $s2_post_t) = stats($s2);
cmp_ok($s2_post_p, '>', 0, 'session 2 re-probes after committed update');
is($s2->query_safe('SELECT answer(true)'), $ref_after, 'session 2 matches updated reference');

# Session 3: fresh backend hits the newly updated shared cache with 0 probes
my $s3 = $node->background_psql('postgres');
$s3->query_safe($setup);
my ($s3_pid, $s3_p, $s3_i, $s3_t) = stats($s3);
isnt($s3_pid, $s2_pid, "session 3 is a distinct backend ($s3_pid != $s2_pid)");
is($s3_p, 0, 'session 3 hits post-update shared cache with 0 probes');
is($s3_t, 0, 'session 3 hits post-update shared cache with 0 heap blocks');
cmp_ok($s3_i, '<=', 1, "session 3 hits post-update shared cache with at most 1 planner metapage block ($s3_i)");
is($s3->query_safe('SELECT answer(true)'), $ref_after, 'session 3 matches updated reference');

# Repeatable read snapshot isolation across concurrent commit
$s2->query_safe('BEGIN ISOLATION LEVEL REPEATABLE READ');
my $rr_ref = $s2->query_safe('SELECT answer(false)');
is($rr_ref, $ref_after, 'repeatable read snapshot sees pre-second-update state');
$writer->query_safe("UPDATE dim_rules SET label = 'after_rr' WHERE id <= 64");
is($s2->query_safe('SELECT answer(true)'), $rr_ref, 'repeatable read does not read future shared entries');
$s2->query_safe('COMMIT');

my $ref_final = $s3->query_safe('SELECT answer(false)');
isnt($ref_final, $ref_after, 'second update changed query result');
is($s3->query_safe('SELECT answer(true)'), $ref_final, 'session 3 sees final committed state');

$s1->quit;
$s2->quit;
$s3->quit;
$writer->quit;
$node->stop;
done_testing();
