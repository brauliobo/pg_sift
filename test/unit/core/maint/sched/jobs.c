/*
 * test/unit/core/maint/sched/jobs.c - the jobs of the maintenance queue on a fake host (core/maint/sched_host.h): coalescing and covered
 * requests, the slots, the backoff of level 0 work, merged requests, held relations, retry deadlines and the order of derived refreshes.
 */
#include "core/maint/sched_host.h"

/* Multi-partition requests that widen to part_id=0 and CLAIMED slots with rerun=1 hit covered() without bumping seq; read-only kick keeps seq flat */
static void
test_covered_fastpath_and_kick_seq(void)
{
	SiftMaintReq r = req(5, 1, SIFT_MK_SPLIT_PART);
	SiftMaintClaim c;
	uint32 seq0;
	uint64 locked0, fast0 = 0;

	fresh(4);
	r.part_id = 1;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	r.part_id = 2;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	locked0 = m->stats.coalesced;
	seq0 = pg_atomic_read_u32(&m->seq);
	for (int p = 1; p <= 500; p++)
	{
		r.part_id = (uint64) p;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	}
	for (int i = 0; i < SIFT_MAINT_COALESCED_SHARDS; i++)
		fast0 += pg_atomic_read_u64(&m->coalesced[i].n);
	SIFT_CHECKF(m->stats.coalesced == locked0 && fast0 == 500 && pg_atomic_read_u32(&m->seq) == seq0,
				"widened part_id=0 hit covered(): locked=%llu fast=%llu seq=%u/%u",
				(unsigned long long) m->stats.coalesced, (unsigned long long) fast0,
				pg_atomic_read_u32(&m->seq), seq0);

	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	r.part_id = 1;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	locked0 = m->stats.coalesced;
	seq0 = pg_atomic_read_u32(&m->seq);
	for (int p = 1; p <= 100; p++)
	{
		r.part_id = (uint64) p;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	}
	SIFT_CHECKF(m->stats.coalesced == locked0 && pg_atomic_read_u32(&m->seq) == seq0,
				"claimed slot with rerun=1 hit covered(): locked=%llu seq=%u/%u",
				(unsigned long long) m->stats.coalesced, pg_atomic_read_u32(&m->seq), seq0);
	SIFT_CHECK(sift_maint_kick(m, &host) == SIFT_KICK_NONE);
	SIFT_CHECKF(pg_atomic_read_u32(&m->seq) == seq0, "read-only kick kept seq flat: %u/%u", pg_atomic_read_u32(&m->seq), seq0);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
}

static void
test_compact_part_replaces_l2(void)
{
	SiftMaintClaim c;
	SiftMaintReq r = req(5, 1, SIFT_MK_COMPACT_L2);

	fresh(4);
	for (uint64 part = 1; part <= 3; part++)
	{
		r.part_id = part;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	}
	SIFT_CHECK(enq(5, 1, SIFT_MK_COMPACT_L2) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(enq(5, 2, SIFT_MK_COMPACT_L2) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.rel == 1 && c.part_id == 1);
	m->cursor[c.slot] = (SiftMaintCursor) {.compact = 1,.compact_part = c.part_id};
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_MORE));
	r.kind = SIFT_MK_COMPACT_PART;
	r.part_id = 1;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(m->queued_tier[SIFT_TIER_P2] == 4);
	SIFT_CHECK(enq(5, 1, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(m->queued_tier[SIFT_TIER_P2] == 2);
	sift_maint_rel_purge(m, 5, 1);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.rel == 2 && c.kind == SIFT_MK_COMPACT_L2);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
}

static void
test_slots_65536_and_coalesce_75pct(void)
{
	SiftMaintClaim c;
	SiftMaintReq r;
	uint32		occ75 = (SIFT_MAINT_SLOTS * 3) / 4;

	SIFT_CHECKF(SIFT_MAINT_SLOTS == 65536, "SIFT_MAINT_SLOTS must be 65536 (got %d)", SIFT_MAINT_SLOTS);
	fresh(4);
	/* Cross int16 boundary (32768) with 40000 distinct relations */
	for (Oid rel = 1; rel <= 40000; rel++)
		SIFT_CHECK(enq(7, rel, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	for (Oid rel = 32768; rel <= 40000; rel++)
		SIFT_CHECK(enq(7, rel, SIFT_MK_COMPACT_PART) == SIFT_ENQ_COALESCED);
	for (int i = 0; i < 100; i++)
	{
		SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	}

	/* Fill past 75% occupancy with per-partition SLAB_FLUSH requests */
	fresh(4);
	r = req(7, 1, SIFT_MK_SLAB_FLUSH);
	for (uint64 p = 1; p <= 1000; p++)
	{
		r.part_id = p;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	}
	for (Oid rel = 2; m->nqueued < occ75; rel++)
	{
		r = req(7, rel, SIFT_MK_SLAB_FLUSH);
		r.part_id = 1;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	}
	SIFT_CHECK(m->nqueued == occ75);

	/* Next request past 75% occupancy collapses queued parallel slots and coalesces to part_id = 0 */
	r = req(7, 1, SIFT_MK_SLAB_FLUSH);
	r.part_id = 1001;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	SIFT_CHECKF(m->nqueued == occ75 - 999, "1000 partitions of rel 1 must collapse to 1 slot: nqueued=%u", m->nqueued);
	for (Oid rel = occ75; m->nqueued < occ75; rel++)
	{
		r = req(7, rel, SIFT_MK_COMPACT_PART);
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	}
	SIFT_CHECK(m->nqueued == occ75);
	r = req(7, 1, SIFT_MK_SLAB_FLUSH);
	r.part_id = 1002;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	r = req(7, 2, SIFT_MK_PEND_DEL_FOLD);
	r.part_id = 99;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	r.part_id = 100;
	SIFT_CHECKF(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED,
				"PEND_DEL_FOLD past 75%% must coalesce to relation-level part_id=0");

	/* Overflow all 65536 slots + refused[64], verify rescan_needed is set and cleared only after drain */
	fresh(4);
	for (Oid rel = 1; rel <= SIFT_MAINT_SLOTS; rel++)
		SIFT_CHECK(enq(7, rel, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	for (Oid rel = SIFT_MAINT_SLOTS + 1; rel <= SIFT_MAINT_SLOTS + SIFT_MAINT_REFUSED + 8; rel++)
		SIFT_CHECK(enq(7, rel, SIFT_MK_COMPACT_PART) == SIFT_ENQ_FULL);
	SIFT_CHECKF(m->rescan_needed && !sift_maint_idle(m), "refuse must set rescan_needed and keep queue non-idle");
	SIFT_CHECKF(!sift_maint_take_rescan(m, 7), "rescan must wait while queue is full and refused[] is non-empty");

	/* Drain first 64 slots via claim+complete (requeues refused[64]), then purge db 8 / remaining rels */
	for (int k = 0; k < SIFT_MAINT_REFUSED; k++)
	{
		SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	}
	SIFT_CHECK(m->nrefused == 0);
	/* Keep rescan_needed blocked while occupancy >= 75% */
	SIFT_CHECKF(!sift_maint_take_rescan(m, 7), "rescan must wait while occupancy >= 75%%");
	/* Drain whole db quickly by dequeuing remaining slots */
	while (m->nqueued > 0)
	{
		int			i = m->queued[m->nqueued - 1];

		sift_maint_dequeue(m, &m->slot[i]);
		sift_maint_slot_free(m, i);
	}
	SIFT_CHECK(m->nqueued == 0 && m->nrefused == 0);
	SIFT_CHECKF(!sift_maint_idle(m), "queue with rescan_needed still pending must not be idle");
	SIFT_CHECKF(sift_maint_kick(m, &host) == SIFT_KICK_SPAWNED, "kick spawns worker for rescan_needed db");
	SIFT_CHECKF(sift_maint_take_rescan(m, 7) && !m->rescan_needed, "take_rescan clears rescan_needed once drained");
	sift_maint_worker_free(m, 0);
	SIFT_CHECK(sift_maint_idle(m));
}

static void
test_l0_backoff_and_watchdog(void)
{
	SiftMaintClaim c;
	SiftMaintReq r;
	TimestampTz l0_max;
	TimestampTz compact_max;

	fresh(4);
	/* L0 drain kinds cap backoff at 30s; compaction caps at 3600s */
	l0_max = (TimestampTz) SIFT_MAINT_L0_BACKOFF_MAX_MS * 1000;
	compact_max = (TimestampTz) SIFT_MAINT_BACKOFF_MAX_MS * 1000;
	SIFT_CHECK(sift_maint_kind_backoff_us(m, SIFT_MK_SLAB_FLUSH, 20) == l0_max);
	SIFT_CHECK(sift_maint_kind_backoff_us(m, SIFT_MK_PEND_DEL_FOLD, 20) == l0_max);
	SIFT_CHECK(sift_maint_kind_backoff_us(m, SIFT_MK_COMPACT_PART, 20) == compact_max);

	/* SIFT_MK_TRACK_SEAL is P0 and named "track_seal" */
	SIFT_CHECK(sift_maint_kind_tier(SIFT_MK_TRACK_SEAL) == SIFT_TIER_P0);
	SIFT_CHECK(sift_maint_kind_of_name("track_seal") == SIFT_MK_TRACK_SEAL);
	SIFT_CHECK(sift_maint_kind_tier(SIFT_MK_DERIVED_REFRESH) == SIFT_TIER_P2);
	SIFT_CHECK(sift_maint_kind_of_name("derived_refresh") == SIFT_MK_DERIVED_REFRESH);

	/* Compaction/scope backoff on rel 1 does not delay L0 drain on rel 1 */
	SIFT_CHECK(enq(7, 1, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) && c.kind == SIFT_MK_COMPACT_PART);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_FAILED));
	SIFT_CHECK(enq(7, 1, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(enq(7, 1, SIFT_MK_PEND_DEL_FOLD) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) &&
			   (c.kind == SIFT_MK_SLAB_FLUSH || c.kind == SIFT_MK_PEND_DEL_FOLD));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) &&
			   (c.kind == SIFT_MK_SLAB_FLUSH || c.kind == SIFT_MK_PEND_DEL_FOLD));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	/* Compact stays backed off until its backoff window elapses */
	SIFT_CHECK(!sift_maint_claim(m, &host, 7, true, &c));

	fresh(4);
	const SiftMaintKind drains[] = {SIFT_MK_SLAB_FLUSH, SIFT_MK_PEND_DEL_FOLD};
	for (int i = 0; i < lengthof(drains); i++)
	{
		SiftMaintKind kind = drains[i];

		r = req(7, 2, kind);
		r.part_id = 1;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
		SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) && c.kind == kind);
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_FAILED));
		r.wake_backoff = true;
		for (int hit = 0; hit <= SIFT_MAINT_L0_WATCHDOG_HITS; hit++)
			SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
		SIFT_CHECK(!sift_maint_claim(m, &host, 7, true, &c));
		clock_now += sift_maint_kind_backoff_us(m, kind, 1);
		SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) && c.kind == kind);
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));

		r.wake_backoff = false;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
		SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_BUSY));
		for (int hit = 1; hit < SIFT_MAINT_L0_WATCHDOG_HITS; hit++)
			SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
		SIFT_CHECK(!sift_maint_claim(m, &host, 7, true, &c));
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_UPGRADED);
		SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) && c.kind == kind);
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	}
	fresh(4);

	for (int i = 0; i < 2; i++)
	{
		r = req(7, 2, SIFT_MK_DERIVED_REFRESH);
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
		SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
		SIFT_CHECK(sift_maint_complete(m, &host, &c, i ? SIFT_MSTEP_DEFERRED : SIFT_MSTEP_BUSY));
		r.wake_backoff = i != 0;
		SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
		SIFT_CHECK(!sift_maint_claim(m, &host, 7, true, &c));
		clock_now += i ? SIFT_MAINT_DEFER_US : SIFT_MAINT_BUSY_US;
		SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
		SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	}

	r = req(7, 2, SIFT_MK_DERIVED_REFRESH);
	r.part_key.refresh = (SiftRefreshPolicy) {.trigger = 2, .dirty = 1, .delay_ms = 1000};
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(!sift_maint_claim(m, &host, 7, true, &c));
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_UPGRADED);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));

	/* TRACK_SEAL (P0) claims ahead of COMPACT_PART (P1) */
	SIFT_CHECK(enq(7, 4, SIFT_MK_COMPACT_PART) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(enq(7, 4, SIFT_MK_TRACK_SEAL) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) && c.kind == SIFT_MK_TRACK_SEAL);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) && c.kind == SIFT_MK_COMPACT_PART);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
}

/* Tier upgrade and wake_backoff clear non-failure defer timers, preserve failure backoff, and bypass covered() while deferred */
static void
test_defer_wake_and_covered(void)
{
	SiftMaintClaim c;
	SiftMaintReq r;
	uint32		seq0;

	/* Higher-tier upgrade clears defer timer when failures == 0 */
	fresh(4);
	r = req(7, 10, SIFT_MK_COMPACT_PART);
	r.tier = SIFT_TIER_P2;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DEFERRED));
	SIFT_CHECK(m->slot[c.slot].failures == 0 && m->slot[c.slot].not_before > clock_now);
	SIFT_CHECK(!sift_maint_claim(m, &host, 7, true, &c));
	r.tier = SIFT_TIER_P0;
	SIFT_CHECKF(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_UPGRADED, "tier upgrade clears defer timer when failures == 0");
	SIFT_CHECK(m->slot[c.slot].not_before == 0 && m->slot[c.slot].backoff_hits == 0);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) && c.tier == SIFT_TIER_P0);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));

	/* wake_backoff bypasses covered() when not_before != 0 and clears defer timer when failures == 0 */
	r = req(7, 11, SIFT_MK_COMPACT_PART);
	r.tier = SIFT_TIER_P1;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_BUSY));
	SIFT_CHECK(m->slot[c.slot].not_before > clock_now);
	/* Non-wake request at same tier is still covered() without touching seq */
	seq0 = pg_atomic_read_u32(&m->seq);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	SIFT_CHECK(pg_atomic_read_u32(&m->seq) == seq0 && m->slot[c.slot].not_before > clock_now);
	/* wake_backoff request is NOT suppressed by covered() and clears not_before */
	r.wake_backoff = true;
	SIFT_CHECKF(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_UPGRADED, "wake_backoff clears defer timer on non-l0-drain slot");
	SIFT_CHECK(m->slot[c.slot].not_before == 0 && m->slot[c.slot].backoff_hits == 0);
	/* Once not_before == 0, wake_backoff is covered() on the fast path */
	seq0 = pg_atomic_read_u32(&m->seq);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	SIFT_CHECK(pg_atomic_read_u32(&m->seq) == seq0);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));

	/* Failure backoff (failures > 0) preserves not_before on both tier upgrade and wake_backoff for non-l0-drain kinds */
	r = req(7, 12, SIFT_MK_COMPACT_PART);
	r.tier = SIFT_TIER_P2;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_FAILED));
	SIFT_CHECK(m->slot[c.slot].failures == 1 && m->slot[c.slot].not_before > clock_now);
	r.tier = SIFT_TIER_P1;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_UPGRADED);
	SIFT_CHECKF(m->slot[c.slot].not_before > clock_now && !sift_maint_claim(m, &host, 7, true, &c),
				"tier upgrade preserves failure backoff when failures > 0");
	r.wake_backoff = true;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);
	SIFT_CHECKF(m->slot[c.slot].not_before > clock_now && !sift_maint_claim(m, &host, 7, true, &c),
				"wake_backoff preserves failure backoff on non-l0-drain slot when failures > 0");
}

/* A request asked again in one transaction keeps the higher tier: an earlier P2 compaction does not pin a later P0 L0 breach, and a default tier resolves to the tier of its kind */
static void
test_req_merge(void)
{
	SiftMaintReq prev = {.kind = SIFT_MK_COMPACT_PART,.tier = SIFT_TIER_P2};

	sift_maint_req_merge(&prev, &(SiftMaintReq) {.kind = SIFT_MK_COMPACT_PART,.tier = SIFT_TIER_P0,.urgency = 24,.wake_backoff = true});
	SIFT_CHECK(prev.tier == SIFT_TIER_P0 && prev.urgency == 24 && prev.wake_backoff);
	sift_maint_req_merge(&prev, &(SiftMaintReq) {.kind = SIFT_MK_COMPACT_PART,.tier = SIFT_TIER_P2});
	SIFT_CHECK(prev.tier == SIFT_TIER_P0 && prev.urgency == 24 && prev.wake_backoff);
	prev = (SiftMaintReq) {.kind = SIFT_MK_COMPACT_PART,.tier = SIFT_TIER_P2};
	sift_maint_req_merge(&prev, &(SiftMaintReq) {.kind = SIFT_MK_COMPACT_PART,.tier = SIFT_MAINT_TIER_DEFAULT,.urgency = 1000});
	SIFT_CHECK(prev.tier == SIFT_TIER_P1 && prev.urgency == 1000);
	prev = (SiftMaintReq) {.kind = SIFT_MK_TAIL_SHRINK,.tier = SIFT_MAINT_TIER_DEFAULT};
	sift_maint_req_merge(&prev, &(SiftMaintReq) {.kind = SIFT_MK_TAIL_SHRINK,.tier = SIFT_MAINT_TIER_DEFAULT});
	SIFT_CHECK(prev.tier == SIFT_TIER_P3);
}

static int	dead_pid_val = 9999;
static int	dead_self_pid(void) { return dead_pid_val; }
static bool dead_holder_alive(int pid) { return pid == 4242; }

/* A held relation is skipped by claim and due_soon, wakes on active claim completion, and is reaped if its holder dies */
static void
test_rel_hold(void)
{
	SiftMaintClaim c;
	SiftMaintHost dead_host = host;
	SiftMaintReq r;

	fresh(4);
	r = req(5, 100, SIFT_MK_COMPACT_PART);
	r.part_id = 1;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECK(sift_maint_rel_claimed(m, 5, 100));

	/* Second request on another rel (101) stays claimable while 100 is held */
	SIFT_CHECK(enq(5, 101, SIFT_MK_SLAB_FLUSH) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_rel_hold(m, &host, 5, 100, 7));
	SIFT_CHECK(sift_maint_rel_held_locked(m, 5, 100));
	SIFT_CHECK(!sift_maint_rel_held_locked(m, 5, 101));

	/* Completing the active claim on 100 wakes the waiter */
	woken = 0;
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	SIFT_CHECK((woken & (1U << 7)) != 0);
	SIFT_CHECK(!sift_maint_rel_claimed(m, 5, 100));

	/* Re-enqueued request on held 100 is not claimed or considered due_soon, while 101 is claimed */
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_due_soon(m, &host, 5));
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c));
	SIFT_CHECK(c.rel == 101);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	SIFT_CHECK(!sift_maint_due_soon(m, &host, 5));
	SIFT_CHECK(!sift_maint_claim(m, &host, 5, true, &c));

	/* Releasing the hold lets 100 be claimed again */
	sift_maint_rel_release(m, &host, 5, 100);
	SIFT_CHECK(!sift_maint_rel_held_locked(m, 5, 100));
	SIFT_CHECK(sift_maint_due_soon(m, &host, 5));
	SIFT_CHECK(sift_maint_claim(m, &host, 5, true, &c) && c.rel == 100);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));

	/* A hold from a dead pid is cleared by sift_maint_reap */
	dead_host.self_pid = dead_self_pid;
	dead_host.pid_alive = dead_holder_alive;
	SIFT_CHECK(sift_maint_rel_hold(m, &dead_host, 5, 102, 3));
	SIFT_CHECK(sift_maint_rel_held_locked(m, 5, 102));
	(void) sift_maint_reap(m, &dead_host);
	SIFT_CHECK(!sift_maint_rel_held_locked(m, 5, 102));
	SIFT_CHECK(m->rel_holds_active == 0);
}

/* F1 BM25 retry deadline set while claimed or coalesced is preserved across complete/defer, with 0 claims before deadline. */
static void
test_f1_retry_deadline_preserved(void)
{
	SiftMaintClaim c;
	SiftMaintReq r = req(1, 77, SIFT_MK_BM25_MERGE);
	SiftMaintReq retry_req = r;
	TimestampTz deadline;

	fresh(2);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_claim(m, &host, 1, true, &c));

	/* While claimed, run_step schedules a 1-hour merge retry deadline and returns DONE. */
	deadline = clock_now + INT64CONST(3600) * USECS_PER_SEC;
	retry_req.not_before = deadline;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &retry_req) == SIFT_ENQ_COALESCED);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));

	/* Coalescing a normal request must not clear the retry deadline. */
	SIFT_CHECK(sift_maint_enqueue(m, &host, &r) == SIFT_ENQ_COALESCED);

	/* Deterministic clock checks: 0 claims at +5s, +30s, +3599s; 1 claim at +3600s. */
	clock_now = deadline - INT64CONST(3595) * USECS_PER_SEC;
	SIFT_CHECK(!sift_maint_claim(m, &host, 1, true, &c));
	clock_now = deadline - INT64CONST(3570) * USECS_PER_SEC;
	SIFT_CHECK(!sift_maint_claim(m, &host, 1, true, &c));
	clock_now = deadline - USECS_PER_SEC;
	SIFT_CHECK(!sift_maint_claim(m, &host, 1, true, &c));
	clock_now = deadline;
	SIFT_CHECK(sift_maint_claim(m, &host, 1, true, &c));

	/* Deferral with an explicit retry deadline also preserves the deadline instead of collapsing to 5s. */
	deadline = clock_now + INT64CONST(1800) * USECS_PER_SEC;
	retry_req.not_before = deadline;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &retry_req) == SIFT_ENQ_COALESCED);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DEFERRED));

	clock_now = deadline - INT64CONST(1790) * USECS_PER_SEC;
	SIFT_CHECK(!sift_maint_claim(m, &host, 1, true, &c));
	clock_now = deadline - USECS_PER_SEC;
	SIFT_CHECK(!sift_maint_claim(m, &host, 1, true, &c));
	clock_now = deadline;
	SIFT_CHECK(sift_maint_claim(m, &host, 1, true, &c));
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
}

#include "core/maint/sched_refresh.h"

/* A derived refresh waits while a level 0 settle of its base runs or is due, and not for one still in its idle period */
static void
test_derived_waits_for_base_settle(void)
{
	SiftMaintClaim c,
				d;
	SiftMaintReq settle = req(7, 20, SIFT_MK_L0_SETTLE),
				refresh = req(7, 21, SIFT_MK_DERIVED_REFRESH);

	fresh(4);
	settle.not_before = clock_now + 1000;
	refresh.urgency = 1000;
	refresh.part_key.refresh.base = 20;
	SIFT_CHECK(sift_maint_enqueue(m, &host, &settle) == SIFT_ENQ_QUEUED);
	SIFT_CHECK(sift_maint_enqueue(m, &host, &refresh) == SIFT_ENQ_QUEUED);
	SIFT_CHECKF(sift_maint_claim(m, &host, 7, true, &c) && c.kind == SIFT_MK_DERIVED_REFRESH, "a settle in its idle period does not hold the refresh");
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	SIFT_CHECK(sift_maint_enqueue(m, &host, &refresh) == SIFT_ENQ_QUEUED);
	clock_now += 1000 * 1000;
	SIFT_CHECKF(sift_maint_claim(m, &host, 7, true, &c) && c.kind == SIFT_MK_L0_SETTLE, "a due settle runs before the refresh of its base");
	SIFT_CHECKF(!sift_maint_claim(m, &host, 7, true, &d), "the refresh waits while the settle runs");
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
	SIFT_CHECK(sift_maint_claim(m, &host, 7, true, &c) && c.kind == SIFT_MK_DERIVED_REFRESH);
	SIFT_CHECK(sift_maint_complete(m, &host, &c, SIFT_MSTEP_DONE));
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_maint_workers] = SIFT_MAINT_MAX_WORKERS;
	test_req_merge();
	test_refresh_batch_vs_shared();
	test_refresh_post_claim_and_guards();
	test_covered_fastpath_and_kick_seq();
	test_compact_part_replaces_l2();
	test_slots_65536_and_coalesce_75pct();
	test_l0_backoff_and_watchdog();
	test_defer_wake_and_covered();
	test_derived_waits_for_base_settle();
	test_rel_hold();
	test_f1_retry_deadline_preserved();
	free(m);
	return sift_check_summary();
}

#ifdef SIFT_TESTING
void sift_maint_test_watch_attempt(SiftMaintTestWatch *w, uint64 part_id) { (void) w; (void) part_id; }
#endif
