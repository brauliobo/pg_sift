# Derived projection and preaggregate indexes (sift_proj, sift_preagg) on a sift_col index and on a sift_table survive pg_dump and pg_restore.
use strict;
use warnings FATAL => 'all';
use lib "$ENV{SIFT_REPO}/test/t/lib";
use SiftTest;
use SiftCompat;
use PostgreSQL::Test::Cluster;
use PostgreSQL::Test::Utils;
use Test::More;

my $src = sift_node('src');
$src->start;
sql($src, 'CREATE EXTENSION pg_sift');
sql($src, q{
	DO $$ BEGIN IF EXISTS (SELECT 1 FROM pg_settings WHERE name = 'sift.test_create_format1') THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
	CREATE TABLE events (k int, g int, v int);
	INSERT INTO events SELECT i, i % 7, i % 13 FROM generate_series(1, 1000) i;
	CREATE INDEX events_col ON events USING sift_col (k, g, v);
	CREATE TABLE orders (k int, g int, v int) USING sift_table;
	INSERT INTO orders SELECT i, i % 7, i % 13 FROM generate_series(1, 1000) i;
	CREATE INDEX events_proj ON events USING sift_proj (g) INCLUDE (v);
	CREATE INDEX orders_rollup ON orders USING sift_preagg (g) INCLUDE (v) WITH (measures = 'sum(v)');
});

my $LIST = q{SELECT string_agg(relation::text || '/' || kind, ',' ORDER BY relation::text) FROM sift.indexes WHERE kind IN ('sift_proj', 'sift_preagg')};
my $want = 'events_proj/sift_proj,orders_rollup/sift_preagg';
is(sql($src, $LIST), $want, 'the source lists both derived indexes');
my $agg_want = sql($src, 'SELECT g, sum(v) FROM orders GROUP BY g ORDER BY g');
my $proj_want = sql($src, 'SELECT g, v FROM events ORDER BY g, v LIMIT 10');

sub restored
{
	my ($name) = @_;
	my $dst = sift_node($name);
	$dst->start;
	return $dst;
}

sub check_restored
{
	my ($dst, $label) = @_;
	is(sql($dst, $LIST), $want, "$label: both derived indexes are listed");
	sql($dst, 'VACUUM events, orders');
	is(sql($dst, 'SELECT g, sum(v) FROM orders GROUP BY g ORDER BY g'), $agg_want, "$label: sift_preagg query parity holds");
	is(sql($dst, 'SELECT g, v FROM events ORDER BY g, v LIMIT 10'), $proj_want, "$label: sift_proj query parity holds");
	is(sql($dst, 'SELECT count(*) FROM sift.check()'), '0', "$label: sift.check() finds no problem");
}

my $plain = $src->basedir . '/dump.sql';
$src->command_ok([ 'pg_dump', '-p', $src->port, '-h', $src->host, '-d', 'postgres', '-f', $plain ], 'pg_dump');
{
	my $dst = restored('dump_psql');
	$dst->command_ok([ 'psql', '-X', '-q', '-1', '-v', 'ON_ERROR_STOP=1', '-p', $dst->port, '-h', $dst->host, '-d', 'postgres', '-f', $plain ],
		'pg_dump | psql in one transaction has no error');
	check_restored($dst, 'psql');
	$dst->stop;
}

my $custom = $src->basedir . '/dump.fc';
$src->command_ok([ 'pg_dump', '-Fc', '-p', $src->port, '-h', $src->host, '-d', 'postgres', '-f', $custom ], 'pg_dump -Fc');
{
	my $dst = restored('restore_j4');
	$dst->command_ok([ 'pg_restore', '-j', '4', '-p', $dst->port, '-h', $dst->host, '-d', 'postgres', $custom ], 'pg_restore -j 4 has no error');
	check_restored($dst, 'pg_restore -j 4');
	$dst->stop;
}

{
	sql($src, q{
		DROP INDEX events_proj;
		CREATE INDEX events_proj ON events USING sift_proj (g, v) WITH (populate = 'async');
		DROP INDEX orders_rollup;
		INSERT INTO orders SELECT i, i % 7, i % 13 FROM generate_series(1001, 32000) i;
		CREATE INDEX orders_rollup ON orders USING sift_preagg (g) INCLUDE (v)
			WITH (populate = 'async', granularity = 'global');
		CREATE TABLE members (g int, tenant_id int, PRIMARY KEY (g, tenant_id));
		INSERT INTO members SELECT i, i % 2 FROM generate_series(0, 6) i;
		CREATE INDEX events_scope ON events USING sift_scope (g)
			WITH (pairs = 'members(g, tenant_id)', measures = 'v', populate = 'async');
	});
	my $schema = $src->basedir . '/schema.fc';
	$src->command_ok([ 'pg_dump', '-Fc', '--schema-only', '-d', $src->connstr('postgres'), '-f', $schema ], 'dump schema without data');
	my $dst = sift_node('restore_async');
	$dst->append_conf('postgresql.conf', "shared_preload_libraries = 'pg_sift'\nsift.async_maintenance = on\nautovacuum = off");
	$dst->start;
	my @restore = ('pg_restore', '--exit-on-error', '-d', $dst->connstr('postgres'));
	$dst->command_ok([ @restore, '--section=pre-data', $schema ], 'restore pre-data');
	for my $table (qw(events orders members))
	{
		my $copy = $src->basedir . "/$table.copy";
		sql($src, "COPY $table TO '$copy'");
		sql($dst, "COPY $table FROM '$copy'");
	}
	sql($dst, 'VACUUM (FREEZE, ANALYZE) events, orders, members');
	$dst->command_ok([ @restore, '--section=post-data', '-j', '2', $schema ], 'restore post-data in parallel after COPY');

	my $indexes = q{'events_proj'::regclass, 'orders_rollup'::regclass, 'events_scope'::regclass};
	is(sql($dst, "SELECT count(*) FROM pg_class WHERE oid IN ($indexes) AND 'populate=async' = ANY(reloptions)"),
		'3', 'all derived indexes retain async population');
	ok($dst->poll_query_until('postgres',
		"SELECT count(*) = 3 AND bool_and(state = 'ready') FROM sift.status() WHERE relation IN ($indexes)"),
		'all three derived indexes become ready');
	is(sql($dst, 'SELECT count(*) FROM sift.check()'), '0', 'the schema-only restore passes sift.check()');

	my @queries = (
		[ events_proj => 'SET enable_sort = off', 'SELECT g, v FROM events ORDER BY g, v LIMIT 10' ],
		[ orders_rollup => 'SET sift.agg_force = on', 'SELECT g, count(*), sum(v) FROM orders GROUP BY g ORDER BY g' ],
		[ events_scope => 'SET sift.agg_force = on', 'SELECT count(*), sum(e.v) FROM events e JOIN members m USING (g) WHERE m.tenant_id = 1' ],
	);
	for my $case (@queries)
	{
		my ($index, $setting, $query) = @$case;
		like(sql($dst, "$setting; EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, FORMAT JSON) $query"),
			qr/"(?:Derived Index|Index Name|Index)": "\Q$index\E"/, "$index serves the restored query");
		my $actual = sql($dst, "$setting; $query");
		is($actual, sql($dst, "SET sift.enable_agg = off; SET sift.enable_scan = off; $query"), "$index has exact native parity");
	}
	$dst->stop;
}
$src->stop;

done_testing();
