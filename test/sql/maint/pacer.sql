-- The pacer of the maintenance worker (core/maint/pacer.h): how long a step sleeps for the pages it writes, whether a step of space or structure starts, and which worker leaves for a request of a
-- tier before its own, all from the load of the foreground. The law and the priority run on the loads and the times the test gives: no clock, no sleep.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
SELECT sift._test_pacer_reset();

-- the priority: a request of a tier that found no free worker makes the workers of the tiers after it leave, for as long as sift.maintenance_naptime (2 s), and no worker leaves for a lower tier
SHOW sift.maintenance_naptime;
SELECT sift._test_pacer_reset();
SELECT tier, sift._test_pacer_yield(tier, 800000000000000) AS leaves_when_nobody_waits FROM generate_series(0, 3) tier;
SELECT sift._test_pacer_starve(1, 800000010000000);
SELECT tier, sift._test_pacer_yield(tier, 800000010500000) AS leaves_half_a_second_after_a_p1_request FROM generate_series(0, 3) tier;
SELECT tier, sift._test_pacer_yield(tier, 800000012500000) AS leaves_two_and_a_half_seconds_after FROM generate_series(0, 3) tier;
SELECT sift._test_pacer_starve(0, 800000020000000);
SELECT tier, sift._test_pacer_yield(tier, 800000020100000) AS leaves_after_a_p0_request FROM generate_series(0, 3) tier;

-- the foreground: one scan in 64 feeds the fast and the slow average (1/16 and 1/256, the slow one never under 1 ms)
SELECT sift._test_pacer_reset();
SELECT sift._test_pacer_foreground(2000, 64) AS first_sample;
SELECT sift._test_pacer_foreground(8000, 64) AS a_slow_scan;
SELECT sift._test_pacer_foreground(8000, 63) AS not_a_full_round_of_64;
SELECT sift._test_pacer_reset();
SELECT sift._test_pacer_foreground(100, 64) AS faster_than_the_floor;
SELECT sift._test_pacer_reset();

-- what a worker last sampled (sift_pacer_snapshot, which sift_internal.maint_pacer reports): the mode, the running backends and the sleep of a P1 step; FULL, 0 and 0 before the first look
SELECT sift._test_pacer_snapshot() AS before_the_first_look;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
