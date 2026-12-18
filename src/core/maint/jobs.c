/*
 * core/maint/jobs.c - the kinds of maintenance job (core/maint/sched.h): their names, tiers and urgencies, and the score a request of a tier ages to
 */
#include "core/maint/sched.h"

#include "datatype/timestamp.h"
#include "port/pg_bitutils.h"

static const struct
{
	uint32		floor;
	uint32		width;
}			tier_range[SIFT_TIERS] = {{10000, 20000}, {1000, 9000}, {200, 800}, {50, 150}};

#define REFRESH_READY_URGENCY 1000

static const struct
{
	const char *name;
	SiftPacerTier tier;
	uint32		urgency;
}			kinds[SIFT_MK_N] = {
	[SIFT_MK_QUARANTINE_MARK] = {"quarantine", SIFT_TIER_P0, 19999},
	[SIFT_MK_SLAB_FLUSH] = {"slab_flush", SIFT_TIER_P0, 0},
	[SIFT_MK_PEND_DEL_FOLD] = {"pend_del", SIFT_TIER_P0, 0},
	[SIFT_MK_COMPACT_PART] = {"compact_l1", SIFT_TIER_P1, 0},
	[SIFT_MK_COMPACT_L2] = {"compact_l2", SIFT_TIER_P2, 0},
	[SIFT_MK_SCOPE_REFRESH] = {"scope_refresh", SIFT_TIER_P2, 0},
	[SIFT_MK_BM25_MERGE] = {"bm25_merge", SIFT_TIER_P1, 0},
	[SIFT_MK_SPLIT_PART] = {"split", SIFT_TIER_P2, 0},
	[SIFT_MK_MERGE_PART] = {"merge", SIFT_TIER_P2, 0},
	[SIFT_MK_TAIL_SHRINK] = {"tail_shrink", SIFT_TIER_P3, 0},
	[SIFT_MK_DERIVED_REFRESH] = {"derived_refresh", SIFT_TIER_P2, 0},
	[SIFT_MK_TRACK_SEAL] = {"track_seal", SIFT_TIER_P0, 0},
	[SIFT_MK_TRACK_PROBE] = {"track_probe", SIFT_TIER_P2, 0},
	[SIFT_MK_L0_SETTLE] = {"l0_settle", SIFT_TIER_P2, 0},
};

SiftPacerTier
sift_maint_kind_tier(SiftMaintKind kind)
{
	return kinds[kind].tier;
}

SiftPacerTier
sift_maint_request_tier(const SiftMaintReq *r)
{
	return r->tier == SIFT_MAINT_TIER_DEFAULT ? sift_maint_kind_tier(r->kind) : (SiftPacerTier) r->tier;
}

/* P1 scales its urgency by the heat of the relation: (urgency + 1) * (1 + fls(heat + 1)) - 1 */
uint32
sift_maint_request_score(SiftMaintShmem *m, const SiftMaintReq *r, SiftPacerTier tier)
{
	uint32		urgency = r->urgency + sift_maint_kind_urgency(r->kind);

	if (r->kind == SIFT_MK_DERIVED_REFRESH)
		urgency = sift_maint_refresh_ready(r->part_key.refresh) ? REFRESH_READY_URGENCY : Max(urgency, 1);
	if (tier == SIFT_TIER_P1)
		urgency = (urgency + 1) * (2 + pg_leftmost_one_pos32(sift_maint_heat(m, r->rel) + 1)) - 1;
	return sift_maint_score(tier, urgency);
}

void
sift_maint_req_merge(SiftMaintReq *prev, const SiftMaintReq *req)
{
	prev->wake_backoff |= req->wake_backoff;
	if (req->kind == SIFT_MK_DERIVED_REFRESH)
		prev->part_key.refresh = sift_maint_refresh_merge(prev->part_key.refresh, req->part_key.refresh);
	prev->urgency = Max(prev->urgency, req->urgency);
	prev->horizon = Max(prev->horizon, req->horizon);
	prev->tier = (int) Min(sift_maint_request_tier(prev), sift_maint_request_tier(req));
}

uint32
sift_maint_kind_urgency(SiftMaintKind kind)
{
	return kinds[kind].urgency;
}

const char *
sift_maint_job_name(SiftMaintKind kind, SiftPacerTier tier pg_attribute_unused())
{
	return kinds[kind].name;
}

const char *
sift_maint_phase_name(SiftMaintPhase phase)
{
	static const char *const names[] = {"queued", "scan", "compact_write", "relocate", "truncate", "waiting_pace",
		"lookup", "preagg", "merge_neighbours", "proj_refresh", "pack_tails", "scope_refresh", "track_seal",
		"plan", "finish", "publish"};

	return names[phase];
}

SiftMaintKind
sift_maint_kind_of_name(const char *job)
{
	for (int k = 0; k < SIFT_MK_N; k++)
		if (strcmp(kinds[k].name, job) == 0)
			return (SiftMaintKind) k;
	return SIFT_MK_N;
}

uint32
sift_maint_score(SiftPacerTier tier, uint32 urgency)
{
	return tier_range[tier].floor + Min(urgency, tier_range[tier].width - 1);
}

uint32
sift_maint_aged_score(uint32 score, SiftPacerTier tier, TimestampTz enqueued_at, TimestampTz now)
{
	uint64		quanta;

	if (tier == SIFT_TIER_P0 || now <= enqueued_at)
		return score;
	quanta = (uint64) (now - enqueued_at) / SIFT_MAINT_AGE_QUANTUM_US;
	return (uint32) Max(score, Min((uint64) score + quanta * SIFT_MAINT_AGE_STEP, SIFT_MAINT_AGED_MAX));
}

uint32
sift_maint_claim_score(const SiftMaintSlot *s, TimestampTz now)
{
	uint32		aged = sift_maint_aged_score(s->score, (SiftPacerTier) s->tier, s->enqueued_at, now);

	if (s->kind != SIFT_MK_DERIVED_REFRESH)
		return aged;
	return Max(aged, sift_maint_score((SiftPacerTier) s->tier, REFRESH_READY_URGENCY));
}

TimestampTz
sift_maint_kind_backoff_us(const SiftMaintShmem *m, SiftMaintKind kind, uint32 failures)
{
	uint64		cap = sift_maint_is_l0_drain(kind) ? SIFT_MAINT_L0_BACKOFF_MAX_MS : SIFT_MAINT_BACKOFF_MAX_MS;
	uint64		ms = Min(((uint64) Max(m->naptime_ms, 1)) << Min(failures, 24), cap);

	return (TimestampTz) ms * 1000;
}
