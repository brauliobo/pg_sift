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
	CREATE TABLE h (k int, g int, v int);
	INSERT INTO h SELECT i, i % 7, i % 13 FROM generate_series(1, 1000) i;
	CREATE INDEX h_sift ON h USING sift_col (k, g, v);
	CREATE TABLE t (k int, g int, v int) USING sift_table;
	INSERT INTO t SELECT i, i % 7, i % 13 FROM generate_series(1, 1000) i;
	CREATE INDEX h_by_g ON h USING sift_proj (g) INCLUDE (v);
	CREATE INDEX t_agg_g ON t USING sift_preagg (g) INCLUDE (v) WITH (measures = 'sum(v)');
});

my $LIST = q{SELECT string_agg(relation::text || '/' || kind, ',' ORDER BY relation::text) FROM sift.indexes WHERE kind IN ('sift_proj', 'sift_preagg')};
my $want = 'h_by_g/sift_proj,t_agg_g/sift_preagg';
is(sql($src, $LIST), $want, 'the source lists both derived indexes');
my $agg_want = sql($src, 'SELECT g, sum(v) FROM t GROUP BY g ORDER BY g');
my $proj_want = sql($src, 'SELECT g, v FROM h ORDER BY g, v LIMIT 10');

sub restored
{
	my ($name, $label) = @_;
	my $dst = sift_node($name);
	$dst->start;
	return $dst;
}

sub check_restored
{
	my ($dst, $label) = @_;
	is(sql($dst, $LIST), $want, "$label: both derived indexes are listed");
	sql($dst, 'VACUUM h, t');
	is(sql($dst, 'SELECT g, sum(v) FROM t GROUP BY g ORDER BY g'), $agg_want, "$label: sift_preagg query parity holds");
	is(sql($dst, 'SELECT g, v FROM h ORDER BY g, v LIMIT 10'), $proj_want, "$label: sift_proj query parity holds");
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
	$src->stop;
	$dst->stop;
}

done_testing();
