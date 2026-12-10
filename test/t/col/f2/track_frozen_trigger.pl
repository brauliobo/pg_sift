use strict;
use warnings FATAL => 'all';
use FindBin;
use lib "$ENV{SIFT_REPO}/test/t/lib";
use SiftTest;
use Test::More;

my $node = sift_node('primary');
$node->append_conf('postgresql.conf', "sift.test_create_format1 = off\nautovacuum = off");
$node->start;
install_sift_test($node, 'requires sift test functions');
$node->safe_psql('postgres', q{
	CREATE FUNCTION track(regclass, OUT build_xid xid, OUT heard bool) RETURNS record
		AS 'pg_sift', 'sift_test_f2_track_xid' LANGUAGE C STRICT;
	CREATE TABLE events (id int PRIMARY KEY, score int);
	INSERT INTO events SELECT n, n FROM generate_series(1, 100) n;
	CREATE INDEX events_col ON events USING sift_col (id, score) WITH (track_changes = 'id');
	SET sift.test_no_track = on;
	DELETE FROM events WHERE id = 1;
});
is($node->safe_psql('postgres', q{SELECT heard FROM track('events_col')}), 'f', 'the missing delete requires a tracking seal');
$node->safe_psql('postgres', 'CREATE EXTENSION pageinspect');
my $xmin = $node->safe_psql('postgres', q{SELECT xmin FROM pg_trigger
	WHERE tgrelid = 'events'::regclass AND tgfoid = 'sift.col_track_old_rows'::regproc});
$node->safe_psql('postgres', 'VACUUM (FREEZE) pg_catalog.pg_trigger');
is($node->safe_psql('postgres', q{SELECT (h.t_infomask & 768) = 768 FROM pg_trigger t
	CROSS JOIN LATERAL (SELECT (regexp_match(t.ctid::text, '\((\d+),(\d+)\)'))[1]::int AS blk,
	                           (regexp_match(t.ctid::text, '\((\d+),(\d+)\)'))[2]::int AS lp) c
	CROSS JOIN LATERAL heap_page_items(get_raw_page('pg_trigger', c.blk)) h
	WHERE t.tgrelid = 'events'::regclass AND t.tgfoid = 'sift.col_track_old_rows'::regproc AND h.lp = c.lp}),
	't', 'the trigger xmin is frozen');
$node->command_ok(['vacuumdb', '--all', '--freeze', '-p', $node->port, '-h', $node->host], 'freeze every catalog tuple');
$node->stop;
my $next = $xmin + 2**31 + 100;
$node->command_ok(['pg_resetwal', '-x', $next, '-u', $next - 1000000, $node->data_dir], 'advance beyond the trigger XID comparison horizon');
my $xact = $node->data_dir . '/pg_xact';
mkdir $xact unless -d $xact;
for my $xid ($next - 1, $next)
{
	my $file = sprintf("%s/%04X", $xact, int($xid / 1048576));
	next if -e $file;
	open my $fh, '>', $file or die "open $file: $!";
	print $fh "\0" x (32 * 8192);
	close $fh;
}
$node->start;

my $seal = q{SELECT sift._test_f2_track_seal_step('events_col', true, NULL)};
my $track = q{SELECT build_xid, heard FROM track('events_col')};
is($node->safe_psql('postgres', $seal), 'done', 'an old frozen trigger can be sealed');
is($node->safe_psql('postgres', q{SELECT heard FROM track('events_col')}), 't', 'the scan can rely on delete tracking');

$node->safe_psql('postgres', q{SET sift.test_no_track = on; DELETE FROM events WHERE id = 2});
my $old = $node->background_psql('postgres');
$old->query_safe('BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY');
my $xmin_old = $old->query_safe('SELECT pg_snapshot_xmin(pg_current_snapshot())');
$node->safe_psql('postgres', 'SELECT pg_current_xact_id()');
is($node->safe_psql('postgres', $seal), 'done', 'maintenance seals against the frozen trigger');
my ($build_xid, $heard) = split /\|/, $node->safe_psql('postgres', $track);
is($heard, 't', 'a new snapshot can rely on delete tracking');
cmp_ok($build_xid, '>', $xmin_old, 'the seal XID follows the older snapshot xmin');
is($old->query_safe($track), "$build_xid|f", 'the older snapshot predates the seal');
is($node->safe_psql('postgres', $seal), 'done', 'maintenance revisits the seal with the older snapshot open');
is($old->query_safe($track), "$build_xid|f", 'the older snapshot keeps the seal XID from freezing');
$old->query_safe('COMMIT');
$old->quit;
is($node->safe_psql('postgres', $seal), 'done', 'maintenance revisits the seal after the older snapshot ends');
is($node->safe_psql('postgres', $track), '2|t', 'the seal XID can now freeze');
$node->safe_psql('postgres', 'REINDEX INDEX CONCURRENTLY events_col');
is($node->safe_psql('postgres', q{SELECT heard FROM track('events_col')}), 't', 'concurrent reindex seals against the same frozen trigger');
$node->stop;
done_testing();
