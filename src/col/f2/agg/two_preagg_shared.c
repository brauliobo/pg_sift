/*
 * col/f2/agg/two_preagg_shared.c - shared physical scan coordinator across compatible Sift Two-Level Aggregate arms:
 * visits each source granule once and reads each (index, gen, cube, granule) payload once across all arms in a cohort.
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/agg/two_preagg.h"
#include "col/f2/agg/two_preagg_int.h"
#include "core/memtrack.h"

typedef struct TwoSharedPayload
{
	Oid			relid;
	uint64		part_gen;
	int			cube;
	uint32		slot;
	SiftPreaggGran gran;
} TwoSharedPayload;

struct TwoSharedScan
{
	TwoPreaggCtx *ctxs;
	int			narms;
	bool	   *missed;
	struct TwoGranSet **served;
	uint64	  **whole_gens;
	int		   *whole_n;
	int		   *whole_cap;
	TwoSharedPayload cache[16];
	int			ncache;
	MemoryContext cache_cx;
};

static bool
arm_whole_done(const TwoSharedScan *sh, int i, uint64 gen)
{
	for (int k = 0; k < sh->whole_n[i]; k++)
		if (sh->whole_gens[i][k] == gen)
			return true;
	return false;
}

static void
arm_whole_add(TwoSharedScan *sh, int i, uint64 gen)
{
	if (sh->whole_n[i] == sh->whole_cap[i])
	{
		const int	ncap = Max(sh->whole_cap[i] * 2, 8);

		sh->whole_gens[i] = sh->whole_gens[i] != NULL
			? repalloc_array(sh->whole_gens[i], uint64, ncap)
			: palloc_array(uint64, ncap);
		sh->whole_cap[i] = ncap;
	}
	sh->whole_gens[i][sh->whole_n[i]++] = gen;
}

void
two_preagg_shared_read_gran(TwoSharedScan *shared, Relation rel, uint64 part_gen,
							const SiftPreaggPart *pp, int cube, uint32 slot, SiftPreaggGran *out)
{
	const Oid	relid = RelationGetRelid(rel);

	for (int i = 0; i < shared->ncache; i++)
		if (shared->cache[i].relid == relid && shared->cache[i].part_gen == part_gen &&
			shared->cache[i].cube == cube && shared->cache[i].slot == slot)
		{
			*out = shared->cache[i].gran;
			SIFT_PREAGG_RSTAT(payload_cache_hits);
			return;
		}
	{
		MemoryContext old = MemoryContextSwitchTo(shared->cache_cx);

		sift_preagg_gran_read_view(rel, pp, cube, slot, out);
		MemoryContextSwitchTo(old);
	}
	if (shared->ncache < lengthof(shared->cache))
		shared->cache[shared->ncache++] = (TwoSharedPayload) {
			.relid = relid,.part_gen = part_gen,.cube = cube,.slot = slot,.gran = *out
		};
}

static void
shared_reset_cache(TwoSharedScan *sh)
{
	sh->ncache = 0;
	MemoryContextReset(sh->cache_cx);
}

static void
shared_flush_all(void *arg)
{
	TwoSharedScan *sh = arg;

	for (int i = 0; i < sh->narms; i++)
		two_preagg_batch_flush(&sh->ctxs[i]);
}

static bool
shared_try_whole_part(void *arg, const SiftF2GranOffer *o)
{
	TwoSharedScan *sh = arg;
	bool		all_ok = true;

	shared_reset_cache(sh);
	for (int i = 0; i < sh->narms; i++)
	{
		if (two_preagg_try_granule(&sh->ctxs[i], o))
			arm_whole_add(sh, i, o->desc->part_gen);
		else
			all_ok = false;
	}
	shared_flush_all(sh);
	return all_ok;
}

static bool
shared_try_granule(void *arg, const SiftF2GranOffer *o)
{
	TwoSharedScan *sh = arg;
	bool		lead_ok = false;

	shared_reset_cache(sh);
	for (int i = 0; i < sh->narms; i++)
	{
		bool		ok;

		if (arm_whole_done(sh, i, o->desc->part_gen))
			ok = true;
		else
			ok = two_preagg_try_granule(&sh->ctxs[i], o);
		if (i == 0)
			lead_ok = ok;
		else if (ok)
			two_preagg_gran_set_add(sh->served[i], o);
		else
			sh->missed[i] = true;
	}
	return lead_ok;
}

bool
sift_agg_unnest_two_level_multi(SiftTwoSharedArm *arms, int narms,
								Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap)
{
	UnRun	   *runs;
	TwoPreaggCtx *ctxs;
	TwoSharedScan sh = {0};
	volatile int n_init = 0;
	bool		ok = true;
	MemoryContext sh_cx;

	if (narms < 1)
		return false;
	sh_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg two shared");
	runs = MemoryContextAllocAligned(sh_cx, (Size) narms * sizeof(UnRun), _Alignof(UnRun), MCXT_ALLOC_ZERO);
	ctxs = MemoryContextAllocAligned(sh_cx, (Size) narms * sizeof(TwoPreaggCtx), _Alignof(TwoPreaggCtx), MCXT_ALLOC_ZERO);
	sh.ctxs = ctxs;
	sh.narms = narms;
	sh.missed = palloc0_array(bool, narms);
	sh.served = palloc0_array(struct TwoGranSet *, narms);
	sh.whole_gens = palloc0_array(uint64 *, narms);
	sh.whole_n = palloc0_array(int, narms);
	sh.whole_cap = palloc0_array(int, narms);
	sh.cache_cx = sift_mem_allocset_create(sh_cx, "sift agg two shared payload");
	for (int i = 1; i < narms; i++)
		sh.served[i] = two_preagg_gran_set_new(sh_cx);

	PG_TRY();
	{
		for (int i = 0; i < narms; i++)
		{
			const SiftTwoExtPlan *ext = ((const SiftTwoExtPlan *) arms[i].plan)->magic == SIFT_TWO_EXT_MAGIC
				? (const SiftTwoExtPlan *) arms[i].plan : NULL;

			arms[i].used_fallback = false;
			arms[i].handled = false;
			if (!two_preagg_ctx_init(&ctxs[i], &runs[i], arms[i].outer_spec, arms[i].outer_group,
									 arms[i].plan, ext, arms[i].inner_spec, arms[i].inner_group,
									 heap, index, keys, nkeys, snap, NULL, arms[i].stats, NULL,
									 i > 0 ? ctxs[0].stored : NIL, &sh))
			{
				ok = false;
				break;
			}
			n_init = i + 1;
		}
		if (ok)
		{
			UnRun	   *lead = ctxs[0].u;
			const SiftF2ExtBatch *b;

			if (ctxs[0].stored != NIL)
				lead->ps.plan = sift_preagg_cover_parts(lead->vet.heap, lead->host, snap, lead->ps.router, ctxs[0].stored,
														&lead->ps.skip_gens, &lead->ps.nskip_gens,
														shared_try_whole_part, &sh);
			lead->ps.gran_sink = shared_try_granule;
			lead->ps.gran_flush = shared_flush_all;
			lead->ps.gran_arg = &sh;
			SIFT_PREAGG_RSTAT(source_traversals);
			lead->pull = sift_f2_pull_begin(lead->host, snap, &lead->ps);
			while ((b = sift_f2_pull_next(lead->pull)) != NULL)
			{
				two_preagg_batch_flush(&ctxs[0]);
				if (!arms[0].used_fallback && ctxs[0].permanent_no_cube && lead->stats->grans_preagg == 0)
				{
					sift_f2_unnest_pull_end(lead);
					ok = false;
					break;
				}
				arms[0].used_fallback = true;
				sift_f2_unnest_batch(lead, b);
			}
			if (ok)
			{
				shared_flush_all(&sh);
				sift_f2_unnest_pull_end(lead);
				arms[0].handled = true;
			}

			for (int i = 1; ok && i < narms; i++)
			{
				if (sh.missed[i])
				{
					UnRun	   *u = ctxs[i].u;

					u->ps.skip_gens = sh.whole_gens[i];
					u->ps.nskip_gens = sh.whole_n[i];
					u->ps.plan = sh.whole_n[i] > 0 ? lead->ps.plan : NULL;
					u->ps.gran_sink = two_preagg_gran_set_skip;
					u->ps.gran_flush = NULL;
					u->ps.gran_arg = sh.served[i];
					u->pull = sift_f2_pull_begin(u->host, snap, &u->ps);
					while ((b = sift_f2_pull_next(u->pull)) != NULL)
					{
						arms[i].used_fallback = true;
						sift_f2_unnest_batch(u, b);
					}
					sift_f2_unnest_pull_end(u);
				}
				arms[i].handled = true;
			}
		}
	}
	PG_FINALLY();
	{
		for (int i = n_init - 1; i >= 0; i--)
			two_preagg_ctx_finish(&ctxs[i]);
		MemoryContextDelete(sh_cx);
	}
	PG_END_TRY();
	return ok;
}
