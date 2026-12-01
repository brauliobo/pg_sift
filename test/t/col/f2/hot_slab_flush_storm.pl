# Hot-partition SIFT_L0_FLUSH_NOW thundering-herd guard: 8 concurrent writers crossing 128 slab pages on 1 hot partition
# with sift.async_maintenance = off trigger a single flush instead of a cascade flush storm.
use strict;
use warnings FATAL => 'all';
use FindBin;
use lib "$ENV{SIFT_REPO}/test/t/lib";
use SiftTest;
use IPC::Run ();
use Test::More;

my $clients = 8;
my $txns_per_client = knob('SIFT_STORM_TXNS', 45, 45);
my $rows_per_txn = 250;
my $total_rows = $clients * $txns_per_client * $rows_per_txn;

my $node = sift_node('hot_storm');
$node->append_conf('postgresql.conf', join("\n",
	"shared_preload_libraries = 'pg_sift'",
	"sift.test_create_format1 = off",
	"sift.async_maintenance = off",
	"autovacuum = off",
	"max_connections = 40"));
$node->start;
install_sift($node);

$node->safe_psql('postgres', q{
	CREATE TABLE events (id bigserial, k int, v int, payload text) WITH (autovacuum_enabled = false);
	CREATE INDEX events_idx ON events USING sift_col (id, k, v);
});

my $script = $node->basedir . '/ins.sql';
open my $fh, '>', $script or die "$script: $!";
print $fh "INSERT INTO events (k, v, payload) SELECT g, g % 100, 'p' FROM generate_series(1, $rows_per_txn) g;\n";
close $fh;

my $wal_before = $node->safe_psql('postgres', 'SELECT pg_current_wal_insert_lsn()');
my ($out, $err) = ('', '');
my $ok = IPC::Run::run([
	'pgbench', '-h', $node->host, '-p', $node->port,
	'-n', '-c', $clients, '-j', $clients, '-t', $txns_per_client, '-f', $script, 'postgres'
], '>', \$out, '2>', \$err);
my $wal_after = $node->safe_psql('postgres', 'SELECT pg_current_wal_insert_lsn()');

ok($ok, "8 concurrent writers completed without errors ($err)");
is($node->safe_psql('postgres', 'SELECT count(*) FROM events'), $total_rows, "all $total_rows rows committed");

my $l0_parts = $node->safe_psql('postgres', q{SELECT count(*) FROM sift.parts('events_idx') WHERE kind = 'immutable'});
cmp_ok($l0_parts, '>=', 1, "at least 1 L0 part flushed past 128 slab pages (parts=$l0_parts)");
cmp_ok($l0_parts, '<=', 2, "at most 2 L0 parts created: no thundering-herd cascade flush storm (parts=$l0_parts)");

my $wal_bytes = $node->safe_psql('postgres', "SELECT pg_wal_lsn_diff('$wal_after', '$wal_before')::bigint");
cmp_ok($wal_bytes, '<', 64 * 1024 * 1024, "WAL stayed bounded ($wal_bytes bytes)");

is($node->safe_psql('postgres', q{SELECT count(*) FROM sift.check('events_idx'::regclass, true)}), 0, 'sift.check passes');
$node->safe_psql('postgres', q{SELECT sift.col_verify('events_idx', true)});
pass('sift.col_verify passes');

$node->stop;
done_testing();
