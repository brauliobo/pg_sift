use strict;
use warnings FATAL => 'all';
use FindBin;
use lib "$ENV{SIFT_REPO}/test/t/lib";
use SiftTest;
use PostgreSQL::Test::Cluster;
use Test::More;

my $primary = sift_node('primary', allows_streaming => 1);
$primary->append_conf('postgresql.conf', "sift.test_create_format1 = off\nautovacuum = off");
$primary->start;
install_sift_test($primary, 'requires sift test functions');
$primary->safe_psql('postgres', q{
	CREATE FUNCTION tail_snapshot(regclass, bigint) RETURNS bytea
		AS 'pg_sift', 'sift_test_f2_tail_snapshot' LANGUAGE C STRICT;
	CREATE FUNCTION tail_read(regclass, bytea, bool) RETURNS bool
		AS 'pg_sift', 'sift_test_f2_tail_read' LANGUAGE C STRICT;
	CREATE TABLE events (id bigint PRIMARY KEY, score int);
	INSERT INTO events SELECT n, n FROM generate_series(1, 20) n;
	CREATE INDEX events_col ON events USING sift_col (id, score)
		WITH (key_order = 'id', track_changes = 'id');
	INSERT INTO events SELECT n, n FROM generate_series(21, 40) n;
	DELETE FROM events WHERE id = 30;
});
$primary->backup('base');
my $standby = PostgreSQL::Test::Cluster->new('standby');
$standby->init_from_backup($primary, 'base', has_streaming => 1);
$standby->start;

my $snapshot = $standby->safe_psql('postgres', q{SELECT quote_literal(tail_snapshot('events_col', 1))});
like($snapshot, qr/^E?'\\+x[0-9a-f]+'$/, 'the partition has a tail');
my $read = "SELECT tail_read('events_col', $snapshot, false)";
my $read_at = "SELECT tail_read('events_col', $snapshot, true)";
is($standby->safe_psql('postgres', $read), 't', 'the tail contains the pending delete');
is($standby->safe_psql('postgres', $read_at), 't', 'the tail of the snapshot version contains the pending delete');

$primary->safe_psql('postgres', q{
	VACUUM events;
	SELECT sift._test_f2_split('events_col', 1, NULL, 41);
	SELECT sift._test_f2_merge('events_col', 2, 41, 1, NULL);
});
$primary->wait_for_catchup($standby, 'replay', $primary->lsn('insert'));
is($standby->safe_psql('postgres', q{SELECT count(*) FROM sift._test_f2_partitions('events_col')}), 1, 'the merge retired the snapshotted partition');
for my $attempt (1, 2)
{
	my ($status, $out, $err) = $standby->psql('postgres', $read, extra_params => ['-v', 'VERBOSITY=verbose']);
	is($status, 3, "attempt $attempt fails on the stale partition");
	like($err, qr/40001: .*partition .* changed during the scan/, "attempt $attempt reports serialization failure");
}
# The read of the snapshot version holds Block 0 on a standby: its tail page, recycled and rewritten, compares the manifest version on the held page
$primary->safe_psql('postgres', q{
	SELECT sift._test_f2_reclaim('events_col');
	INSERT INTO events SELECT n, n FROM generate_series(41, 400) n;
	DELETE FROM events WHERE id BETWEEN 100 AND 120;
	VACUUM events;
});
$primary->wait_for_catchup($standby, 'replay', $primary->lsn('insert'));
for my $attempt (1, 2)
{
	my ($status, $out, $err) = $standby->psql('postgres', $read_at, extra_params => ['-v', 'VERBOSITY=verbose']);
	is($status, 3, "attempt $attempt at the snapshot version fails on the recycled tail");
	like($err, qr/40001: .*recycled during the scan/, "attempt $attempt at the snapshot version reports serialization failure");
}
$primary->stop;
$standby->stop;
done_testing();
