# A brand-new primary connection running VACUUM attaches the shared standby-horizon ring instead of using a process-local ring, keeping hot-standby RR queries free of snapshot conflicts.
use strict;
use warnings FATAL => 'all';
use FindBin;
use lib "$ENV{SIFT_REPO}/test/t/lib";
use SiftTest;
use PostgreSQL::Test::Cluster;
use Test::More;

my $primary = sift_node('primary', allows_streaming => 1);
$primary->append_conf('postgresql.conf',
	"shared_preload_libraries = 'pg_sift'\nsift.test_create_format1 = off\nautovacuum = off\nsift.standby_conflicts = on\n");
$primary->start;
install_sift($primary);

$primary->backup('base');
my $standby = PostgreSQL::Test::Cluster->new('standby');
$standby->init_from_backup($primary, 'base', has_streaming => 1);
$standby->append_conf('postgresql.conf',
	"hot_standby_feedback = off\nmax_standby_streaming_delay = 50ms\nwal_receiver_status_interval = 1s\n");
$standby->start;

$primary->safe_psql('postgres', q{
	CREATE TABLE items (k int PRIMARY KEY, v int, pad text) USING sift_table;
	INSERT INTO items SELECT g, g, repeat('x', 40) FROM generate_series(1, 5000) g;
	SELECT * FROM sift.maintain('items');
});
for (1 .. 3)
{
	$primary->safe_psql('postgres', 'SELECT pg_current_xact_id()');
}
$primary->wait_for_catchup($standby);

my $sb = $standby->background_psql('postgres', on_error_stop => 0);
my $before = $sb->query_safe(q{
	BEGIN ISOLATION LEVEL REPEATABLE READ;
	SELECT count(*) FROM items;
});
is($before, 5000, 'standby RR snapshot sees all 5000 rows');

$primary->safe_psql('postgres', 'DELETE FROM items WHERE k <= 4000;');
for (1 .. 5)
{
	$primary->safe_psql('postgres', 'SELECT pg_current_xact_id()');
}

# Brand-new primary connection must attach the shared standby-horizon ring during VACUUM.
$primary->safe_psql('postgres', 'VACUUM items;');
$primary->wait_for_catchup($standby);

my $after = $sb->query_safe('SELECT count(*) FROM items;');
is($after, 5000, 'standby RR query completes without recovery conflict');
$sb->query_safe('COMMIT;');
$sb->quit;

my $confl = $standby->safe_psql('postgres',
	"SELECT pg_stat_force_next_flush(); SELECT confl_snapshot FROM pg_stat_database_conflicts WHERE datname = 'postgres';");
$confl =~ s/.*\n//s;
is($confl, 0, 'confl_snapshot remains 0 on standby');

done_testing();
