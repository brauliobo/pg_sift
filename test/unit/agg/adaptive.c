#include "postgres.h"

#include "agg/planning.h"
#include "core/runtime.h"
#include "test/common/testrng.h"

typedef struct AdaptiveCheck
{
	bool		best_first, stable, followed, explored, sparse;
	int			bad;
	uint32		reorders;
} AdaptiveCheck;

typedef struct SipAdaptCheck
{
	uint64		probed, total, missed;
	uint32		disables, reenables;
	int			rejected;
	bool		disabled, prunes;
} SipAdaptCheck;

static SiftRng rng;

static uint64
rnd(void)
{
	return sift_rng_next(&rng);
}

/* what a conjunct really does to a row, for the simulated granules: the share that passes and the nanoseconds */
typedef struct SimOp
{
	double		pass;
	double		ns;
} SimOp;

/* A granule through the pipeline in its order: the measures of each conjunct from the rows it gets; false when the order breaks the error groups */
static bool
sim_granule(SiftAdaptivePipeline *p, const SimOp *sim, bool *survived)
{
	uint16		n;
	const uint16 *order = sift_apipe_order(p, &n);
	double		rows = 2048;
	uint8		seen_group = 0;
	bool		ok = true;

	for (uint16 i = 0; i < n; i++)
	{
		const SiftAdaptOp *op = &p->ops[order[i]];
		const uint32 in = (uint32) rows,
					out = (uint32) (rows * sim[order[i]].pass);

		if (op->stage != SPSTAGE_SKIP_INDEX && op->barrier_group < seen_group)
			ok = false;
		if (op->stage != SPSTAGE_SKIP_INDEX)
			seen_group = op->barrier_group;
		sift_apipe_record(p, order[i], in, out, sim[order[i]].ns * in, 0);
		rows = out;
	}
	*survived = rows >= 1;
	return ok;
}

static void
build_pipe(SiftAdaptivePipeline *p)
{
	sift_apipe_init(p);
	sift_apipe_add(p, 0, 0, SPSTAGE_SKIP_INDEX, 0);
	sift_apipe_add(p, 1, 1, SPSTAGE_VEXPR, 0);
	sift_apipe_add(p, 2, 2, SPSTAGE_FALLBACK, 0);
	sift_apipe_add(p, 3, 3, SPSTAGE_SIP_VEC, 0);
	sift_apipe_add(p, 4, 4, SPSTAGE_COMPRESSED, 1);
	sift_apipe_start(p);
}

static int
violations(SiftAdaptivePipeline *p, const SimOp *sim, int granules)
{
	int			bad = 0;
	bool		survived;

	for (int g = 0; g < granules; g++)
	{
		bad += !sim_granule(p, sim, &survived);
		sift_apipe_granule_done(p, survived);
	}
	return bad;
}

/*
 * sift._test_apipe(OUT moved_best_first bool, OUT barrier_violations int4, OUT reorders int4, OUT near_ranks_stable bool, OUT drift_followed bool,
 * OUT explored bool, OUT dense_after_empty bool)
 */
static AdaptiveCheck
check_order(void)
{
	SiftAdaptivePipeline p;
	/* skip index; vexpr (dear, passes most); fallback (cheap and selective: it should lead the group); sip (cheap, passes most); the group-1 conjunct (cheaper than all, selective) */
	SimOp		sim[5] = {{0.9, 2}, {0.9, 40}, {0.02, 8}, {0.95, 12}, {0.01, 1}};
	SimOp		near[5] = {{0.9, 2}, {0.5, 10}, {0.5, 10.5}, {0.5, 11}, {0.5, 1}};
	SimOp		drift[5] = {{0.9, 2}, {0.02, 8}, {0.9, 40}, {0.95, 12}, {0.5, 1}};
	int			bad;
	uint32		reorders;
	bool		best_first,
				stable,
				followed,
				explored = false;

	sift_rng_seed(&rng, UINT64CONST(0x9E3779B97F4A7C15));
	build_pipe(&p);
	bad = violations(&p, sim, 200);
	reorders = p.reorders;
	/* among the conjuncts of group 0 the selective cheap one (slot 2) leads, the group 1 one is last, the skip index is before all */
	best_first = p.order[0] == 0 && p.order[1] == 2 && p.order[4] == 4;

	build_pipe(&p);
	bad += violations(&p, near, 400);
	stable = p.reorders == 0;

	build_pipe(&p);
	bad += violations(&p, drift, 100);
	/* the data changes: what was dear and passed most is now selective, and what was selective passes most */
	bad += violations(&p, sim, 300);
	followed = p.order[1] == 2;
	build_pipe(&p);
	for (int g = 0; g < 2 * SIFT_APIPE_EXPLORE_GRAN + 1; g++)
	{
		uint16		n;
		bool		survived;

		bad += !sim_granule(&p, sim, &survived);
		sift_apipe_granule_done(&p, survived);
		explored |= sift_apipe_order(&p, &n)[1] != p.order[1];
	}
	build_pipe(&p);
	for (int g = 0; g < 30; g++)
		sift_apipe_granule_done(&p, false);
	return (AdaptiveCheck) {best_first, stable, followed, explored, !sift_apipe_dense(&p), bad, reorders};
}

#define GRANULE_BATCHES	4

static SipAdaptCheck
check_sip_adapt(int granules, int head, int head_match, int tail_match)
{
	const int64 members = 10000;
	SiftSipFilter *sip = sift_sip_create(CurrentMemoryContext, SVEC_I64, members, sift_sip_budget_bytes());
	SiftSipProbeState ps = {0};
	int64	   *keys = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * 8 + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	SiftVec		v = {.type = SVEC_I64,.dense = true,.all_valid = true,.data = keys,.len = SIFT_VEC_LEN};
	uint64		mask[SIFT_VEC_WORDS];
	bool		is_member[SIFT_VEC_LEN];
	int64		after_in = 0,
				after_rejected = 0,
				missed = 0;
	uint32		reenables_seen = 0;
	bool		prunes;

	sift_rng_seed(&rng, UINT64CONST(0xD1B54A32D192ED03));
	sift_aggkern_init();
	for (int64 k = 0; k < members; k++)
		sift_sip_insert_i64(sip, k);
	sift_sip_finalize(sip);
	for (int g = 0; g < granules; g++)
	{
		const int	match = g < head ? head_match : tail_match;

		for (int bt = 0; bt < GRANULE_BATCHES; bt++)
		{
			for (int i = 0; i < SIFT_VEC_LEN; i++)
			{
				is_member[i] = (int) (rnd() % 100) < match;
				keys[i] = is_member[i] ? (int64) (rnd() % members) : members + 1 + (int64) (rnd() % 1000000);
			}
			memset(mask, 0xFF, sizeof(mask));
			sift_sip_probe_vec_adapt(sip, &ps, &v, mask);
			for (int i = 0; i < SIFT_VEC_LEN; i++)
			{
				const bool	kept = (mask[i >> 6] >> (i & 63)) & 1;

				missed += is_member[i] && !kept;
				if (reenables_seen > 0 && g >= head)
				{
					after_in += !is_member[i];
					after_rejected += !is_member[i] && !kept;
				}
			}
		}
		sift_sip_adapt_granule_end(&ps);
		reenables_seen = ps.auto_reenables;
	}
	prunes = !sift_sip_probe_granule(sip, members + 10, members + 20, NULL) && sift_sip_probe_granule(sip, 5, 10, NULL);

	sift_sip_free(sip);
	pfree(keys);
	return (SipAdaptCheck) {
		ps.stats.rows_in, (uint64) granules * GRANULE_BATCHES * SIFT_VEC_LEN, missed,
		ps.auto_disables, ps.auto_reenables, after_in > 0 ? after_rejected * 100 / after_in : -1, ps.vec_disabled, prunes
	};
}
#include "test/common/check.h"

int
main(void)
{
	AdaptiveCheck order = check_order();
	SipAdaptCheck c;

	SIFT_CHECK(order.best_first && order.bad == 0 && order.reorders == 1);
	SIFT_CHECK(order.stable && order.followed && order.explored && order.sparse);
	sift_cpu_init();
	c = check_sip_adapt(100, 100, 90, 90);
	SIFT_CHECK(c.probed <= 32768 && c.probed * 100 / c.total == 3);
	SIFT_CHECK(c.disables == 1 && c.reenables == 0 && c.disabled && c.prunes && c.missed == 0);
	c = check_sip_adapt(100, 100, 5, 5);
	SIFT_CHECK(c.probed == c.total && c.disables == 0 && !c.disabled && c.missed == 0);
	c = check_sip_adapt(216, 16, 95, 2);
	SIFT_CHECK(c.disables == 1 && c.reenables >= 1 && !c.disabled && c.rejected >= 85 && c.missed == 0);
	c = check_sip_adapt(300, 300, 80, 80);
	SIFT_CHECK(c.disables == 1 && c.reenables == 0 && c.disabled && c.probed * 100 / c.total < 10);
	return 0;
}
