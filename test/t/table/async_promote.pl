# sift_table promotion off the writer's path (sift.async_maintenance): the backend that closes a write buffer asks a worker to promote it, so a
# load that commits as it goes ends with column segments and no VACUUM; the rows are a heap twin's, a crash while the writers and the worker
# run loses none of a committed transaction and splits none, and with sift.async_maintenance off the writer promotes it itself.
use strict;
use warnings FATAL => 'all';
use FindBin;
use lib "$ENV{SIFT_REPO}/test/t/lib";
use SiftTest;
use PostgreSQL::Test::Cluster;
use PostgreSQL::Test::Utils;
use Test::More;
use IPC::Run qw(start finish);

my $clients = 4;
my $txns = knob('SIFT_TXNS', 2000, 1500);
my $node = sift_node('async_promote');
$node->append_conf('postgresql.conf', "autovacuum = off\nsift.test_create_format1 = on\nsift.async_maintenance = on\nsift.maintenance_naptime = 200ms\nsift.log_min_duration = 0\n"
	. "max_parallel_maintenance_workers = 0");
$node->start;
install_sift($node);

my %previous;
sub scan_work
{
	my ($path, $offset, $pages, $segments, $participants, $turns) = @_;
	my ($requests, $comparisons, $moves, $changes, $peak, $scans) = (0) x 6;
	for (split /\n/, slurp_file($node->logfile, $offset))
	{
		next unless /buffer walk pages=(\d+) comparisons=(\d+) transitions=(\d+) reversals=(\d+) map=(\d+)/;
		$requests += $1;
		$comparisons += $2;
		$moves += $3;
		$changes += $4;
		$peak = $5 if $5 > $peak;
		$scans++;
	}
	note "$path participants=$scans pages=$requests comparisons=$comparisons transitions=$moves reversals=$changes map=$peak";
	is($scans, $participants, 'scan participants');
	is($requests, $pages, 'one request per page');
	is($changes, $turns, 'direction changes');
	cmp_ok($moves, '>=', $segments - 1, 'crossed the segments');
	cmp_ok($comparisons, '<=', 2 * $pages + $segments * ($participants + $turns), 'linear segment lookup');
	cmp_ok($peak, '<=', 32 * 1024, 'bounded page map per participant');
	my $first = $previous{$path}{first} //= $peak;
	my $last = $previous{$path}{work} // $comparisons;
	cmp_ok($peak * 4, '<=', $first * 5, 'stable map size');
	cmp_ok($comparisons, '<=', 5 * $last, 'linear growth');
	$previous{$path}{work} = $comparisons;
}

subtest 'F1 write buffer traversal' => sub {
	my $writer = $node->background_psql('postgres');
	my $reader = $node->background_psql('postgres');
	for ($writer, $reader)
	{
		$_->query_safe(q{
			SET sift.test_limits = 'tbl_wbuf_min_kb=32';
			SET sift.async_maintenance = off;
			SET sift.enable_agg = off;
			SET max_parallel_workers_per_gather = 0;
			SET work_mem = '4MB';
			SET maintenance_work_mem = '8MB';
			SET log_min_messages = debug1;
		});
	}
	is($writer->query_safe('SHOW block_size'), 8192, '8 KiB pages');
	my $create = q{
		CREATE TABLE buffers (id int, v text) USING sift_table WITH (autovacuum_enabled = false, parallel_workers = 2);
		SELECT sift.table_set_option('buffers', 'write_buffer_limit', '32kB');
	};
	my $mix = q{SELECT count(*) FILTER (WHERE kind = 'sealed buffer'), count(*) FILTER (WHERE kind = 'buffer'),
		count(*) FILTER (WHERE kind = 'columns'), (sum(bytes) FILTER (WHERE kind IN ('buffer','sealed buffer')) / 8192)::int
		FROM sift.table_segments('buffers')};
	my $payload = q{repeat(md5(i::text), 125)};
	$writer->query_safe("BEGIN; $create");
	my $capacity = $writer->query_safe("SELECT pg_size_bytes(sift.table_get_option('buffers', 'write_buffer_limit')) / 8192");
	$writer->query_safe("INSERT INTO buffers SELECT i, $payload FROM generate_series(1, $capacity) i");
	my $batch = $writer->query_safe('SELECT count(*) FROM buffers');
	is($writer->query_safe($mix), "0|1|0|$batch", 'single buffer with one row per page');
	$writer->query_safe('ROLLBACK');
	for my $sealed (2, 8, 32)
	{
		$writer->query_safe("$create CREATE TABLE twin (LIKE buffers) USING heap");
		is($writer->query_safe("SELECT major FROM sift.index_format('buffers')"), 1, 'F1');
		is($writer->query_safe("SELECT sift.table_get_option('buffers', 'write_buffer_limit')"), '32kB', '32 KiB option');
		my $rows = $batch * $sealed + 1;
		$writer->query_safe("BEGIN; INSERT INTO twin SELECT i, $payload FROM generate_series(1, $rows) i");
		my $lo = 1;
		for my $n (1 .. $sealed)
		{
			my $hi = $n * $batch + 1;
			$writer->query_safe("INSERT INTO buffers SELECT i, $payload FROM generate_series($lo, $hi) i");
			is($writer->query_safe($mix), "$n|1|0|$hi", "$n sealed, one open, $hi pages");
			$lo = $hi + 1;
		}
		my $select = 'SELECT id, md5(v) FROM buffers';
		my $oracle = $writer->query_safe('SELECT id, md5(v) FROM twin ORDER BY id');
		is($writer->query_safe($select), $oracle, 'writer sees its rows in page order');
		is($reader->query_safe('SELECT count(*) FROM buffers'), 0, 'reader sees no uncommitted rows');
		$writer->query_safe('COMMIT');
		my $explain = "EXPLAIN (ANALYZE, BUFFERS, WAL, TIMING OFF) $select";
		my $segments = $sealed + 1;
		my $offset = -s $node->logfile;
		my $plan = $reader->query_safe($explain);
		scan_work('serial', $offset, $rows, $segments, 1, 0);
		note $plan;
		like($plan, qr/Seq Scan on buffers .*actual rows=$rows(?:\.0+)? loops=1/, 'serial completion');
		unlike($plan, qr/temp (read|written)/, 'no serial spill');
		is($reader->query_safe($select), $oracle, 'reader sees committed rows in page order');
		$reader->query_safe(q{SET max_parallel_workers_per_gather = 2; SET min_parallel_table_scan_size = 0;
			SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0; SET parallel_leader_participation = off});
		$offset = -s $node->logfile;
		$plan = $reader->query_safe($explain);
		scan_work('parallel', $offset, $rows, $segments, 3, 0);
		note $plan;
		like($plan, qr/Workers Launched: 2.*Parallel Seq Scan on buffers/s, 'parallel scan in two workers');
		unlike($plan, qr/temp (read|written)/, 'no parallel spill');
		my @parallel = split /\n/, $reader->query_safe($select);
		my @expected = split /\n/, $oracle;
		is_deeply([sort @parallel], [sort @expected], 'parallel results match the heap');
		$reader->query_safe('SET max_parallel_workers_per_gather = 0');
		$offset = -s $node->logfile;
		$reader->query_safe('ANALYZE buffers');
		scan_work('analyze', $offset, $rows, $segments, 1, 0);
		is($reader->query_safe("SELECT reltuples::int FROM pg_class WHERE oid = 'buffers'::regclass"), $rows, 'ANALYZE sees every row');
		$offset = -s $node->logfile;
		$reader->query_safe("BEGIN; DECLARE c SCROLL CURSOR FOR $select");
		is($reader->query_safe("FETCH $rows FROM c"), $oracle, 'scroll forward');
		my $steps = $rows - 1;
		is($reader->query_safe("FETCH BACKWARD $steps FROM c"), join("\n", reverse @expected[0 .. $#expected - 1]), 'scroll back');
		is($reader->query_safe("FETCH $steps FROM c"), join("\n", @expected[1 .. $#expected]), 'scroll forward again');
		$reader->query_safe('COMMIT');
		scan_work('scroll', $offset, $rows + 2 * $steps, $segments, 1, 2);
		$offset = -s $node->logfile;
		my $twice = $reader->query_safe(qq{
			SELECT id, md5(v) FROM generate_series(1,2) n,
				LATERAL (SELECT * FROM buffers WHERE id >= n - 1 OFFSET 0) b
		});
		is($twice, "$oracle\n$oracle", 'parameterized rescan returns each row twice');
		scan_work('rescan', $offset, 2 * $rows, $segments, 2, 0);
		$writer->query_safe("BEGIN; INSERT INTO buffers VALUES (0, repeat('a', 4000)); ROLLBACK");
		is($reader->query_safe($select), $oracle, 'reader sees no rolled back row');
		is($writer->query_safe($select), $oracle, 'writer sees no rolled back row');
		is($reader->query_safe(q{
			SELECT count(*) FROM ((TABLE buffers EXCEPT ALL TABLE twin) UNION ALL (TABLE twin EXCEPT ALL TABLE buffers)) d
		}), 0, 'exact heap parity');
		is($reader->query_safe("SELECT count(*) FROM sift.check('buffers')"), 0, 'structural check');
		my $pid = $reader->query_safe('SELECT pg_backend_pid()');
		$writer->query_safe('BEGIN; SELECT pg_advisory_xact_lock(7103)');
		$reader->query_until(qr/scanning/, "\\echo scanning\n" . qq{
			DO \$\$ BEGIN
				PERFORM pg_advisory_xact_lock(7103) FROM buffers WHERE id = $batch + 1;
				RAISE EXCEPTION 'expected cancellation';
			EXCEPTION WHEN query_canceled THEN NULL;
			END \$\$;
		} . "\n");
		my $waiting = "SELECT EXISTS (SELECT FROM pg_locks WHERE pid = $pid AND locktype = 'advisory' AND NOT granted)";
		ok($node->poll_query_until('postgres', $waiting), 'reader paused after a segment');
		is($writer->query_safe("SELECT pg_cancel_backend($pid)"), 't', 'cancel the scan');
		is($reader->query_safe($select), $oracle, 'same backend scans after subtransaction abort');
		$writer->query_safe('COMMIT; DROP TABLE buffers, twin');
	}
	$reader->quit;
	$writer->quit;
};

my $worker = qr/table maintenance worker finished/;
my $digest = 'SELECT count(*) || $$:$$ || count(DISTINCT id) || $$:$$ || sum(id) || $$:$$ || sum(length(v)) || $$:$$ || count(*) FILTER (WHERE v <> repeat(chr(97 + (id %% 26)::int), 300 + (id %% 400)::int)) FROM %s';
sub digest { return $node->safe_psql('postgres', sprintf($digest, $_[0])); }
sub segs { return $node->safe_psql('postgres', "SELECT count(*) FROM sift.table_segments('s') WHERE kind = '$_[0]'"); }

$node->safe_psql('postgres', 'CREATE TABLE s (id bigint, v text) USING sift_table WITH (autovacuum_enabled = false); SELECT sift.table_set_option(\'s\', \'write_buffer_limit\', \'2048kB\'); SELECT sift.table_set_option(\'s\', \'async_promote\', \'on\'); CREATE TABLE h (id bigint, v text) USING heap');
my $dir = PostgreSQL::Test::Utils::tempdir;
open(my $f, '>', "$dir/w.sql") or die;
print $f "\\set cnt :cnt + 1\n\\set id :client_id * 1000000 + :cnt\nBEGIN;\n"
	. "INSERT INTO s VALUES (:id, repeat(chr(97 + (:id % 26)), 300 + (:id % 400)));\n"
	. "INSERT INTO h VALUES (:id, repeat(chr(97 + (:id % 26)), 300 + (:id % 400)));\nEND;\n";
close $f;
my @bench = ('pgbench', '-n', '-h', $node->host, '-p', $node->port, '-c', $clients, '-j', $clients, '-D', 'cnt=0', '-f', "$dir/w.sql");

subtest 'the worker promotes what the writers closed, with no VACUUM' => sub {
	my $offset = -s $node->logfile;
	$node->command_ok([ @bench, '-t', $txns, 'postgres' ], 'writers commit one row at a time');
	ok($node->wait_for_log($worker, $offset), 'a worker ran');
	# a request within the naptime of the last one is not made: one more close, after it, settles whatever is left. The request of the writer that closes the buffer
	# can reach the worker before the writer commits, with the rows not final, and the worker is gone when they are: the batch is made again until nothing waits
	sleep 1;
	my $settled = 0;
	for my $round (1 .. 4)
	{
		my ($lo, $hi) = (6000 * ($round - 1) + 1, 6000 * $round);
		for my $t ('s', 'h')
		{
			$node->safe_psql('postgres', "INSERT INTO $t SELECT i, repeat(chr(97 + (i % 26)), 300 + (i % 400)) FROM generate_series($lo, $hi) i");
		}
		for (1 .. 40)
		{
			$settled = $node->safe_psql('postgres', "SELECT count(*) = 0 FROM sift.table_segments('s') WHERE kind = 'sealed buffer'") eq 't';
			last if $settled;
			select(undef, undef, undef, 0.25);
		}
		last if $settled;
	}
	ok($settled, 'no closed write buffer waits');
	cmp_ok(segs('columns'), '>', 0, 'column segments exist');
	is(digest('s'), digest('h'), 'the rows are the heap twin\'s, every one with its bytes');
};

subtest 'a crash while the writers and the worker run' => sub {
	$node->safe_psql('postgres', 'TRUNCATE s; TRUNCATE h');
	my ($out, $err) = ('', '');
	my $h = start([ @bench, '-T', '30', 'postgres' ], '>', \$out, '2>', \$err);
	sleep 1;
	$node->stop('immediate');
	finish($h);
	$node->start;
	my $d = digest('s');
	is($d, digest('h'), 'the same rows as the twin after crash recovery');
	like($d, qr/^[1-9]\d*:/, 'and some rows');
	$node->safe_psql('postgres', 'VACUUM s');
	is(digest('s'), $d, 'the same rows after VACUUM');
};

subtest 'with sift.async_maintenance off the writer promotes it itself' => sub {
	$node->safe_psql('postgres', 'TRUNCATE s; TRUNCATE h; VACUUM s');
	select(undef, undef, undef, 0.5);
	my $offset = -s $node->logfile;
	my $load = 'SET sift.async_maintenance = off; DO $$ BEGIN FOR i IN 1 .. 30 LOOP INSERT INTO s SELECT g, repeat(chr(97 + (g % 26)::int), 300 + (g % 400)::int) FROM generate_series(i * 1000, i * 1000 + 999) g; COMMIT; END LOOP; END $$';
	$node->safe_psql('postgres', $load);
	cmp_ok(segs('columns'), '>', 0, 'column segments right after the load');
	sleep 1;
	unlike(slurp_file($node->logfile, $offset), $worker, 'no worker ran');
};

# whoever looks at the table asks again once the transaction is over: a scan, and a SiftAgg aggregate (which does not scan the table)
my %readers = ('a table scan' => ['SET sift.enable_agg = off', 'SELECT count(*) FROM s', qr/Seq Scan/],
			   'a SiftAgg aggregate' => ['SET sift.enable_agg = on', 'SELECT count(*), sum(id) FROM s', qr/Custom Scan \(Sift Aggregate\)/]);
foreach my $reader (sort keys %readers)
{
	subtest "a request that found only uncommitted rows is not lost ($reader)" => sub {
		$node->safe_psql('postgres', 'TRUNCATE s; TRUNCATE h; VACUUM s');
		select(undef, undef, undef, 0.5);
		my $offset = -s $node->logfile;
		my $a = $node->background_psql('postgres');
		# the writer closes write buffers inside its transaction and asks for them to be settled: its rows are not final, the worker has nothing to do and leaves
		$a->query_safe('BEGIN');
		$a->query_safe('INSERT INTO s SELECT g, repeat(chr(97 + (g % 26)::int), 300 + (g % 400)::int) FROM generate_series(1, 8000) g');
		ok($node->wait_for_log($worker, $offset), 'a worker ran and left');
		cmp_ok(segs('sealed buffer'), '>', 0, 'closed write buffers wait for the transaction');
		$a->query_safe('COMMIT');
		$a->quit;
		my ($set, $query, $plan) = @{ $readers{$reader} };
		like($node->safe_psql('postgres', "$set; EXPLAIN $query"), $plan, 'the plan of the reader');
		# no other write buffer closes
		my $settled = 0;
		for (1 .. 60)
		{
			$node->safe_psql('postgres', "$set; $query");
			$settled = segs('sealed buffer') == 0;
			last if $settled;
			select(undef, undef, undef, 0.25);
		}
		ok($settled, 'the closed write buffers are promoted after the commit, with no other buffer closing');
		is(digest('s'), '8000:8000:' . $node->safe_psql('postgres', 'SELECT sum(g) FROM generate_series(1, 8000) g') . ':'
			. $node->safe_psql('postgres', 'SELECT sum(300 + (g % 400)) FROM generate_series(1, 8000) g') . ':0', 'every row with its bytes');
	};
}

$node->stop;
done_testing();
