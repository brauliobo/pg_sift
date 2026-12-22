/*
 * col/f2/agg/two_preagg_shared_run.c - shared cohort scan loop, hybrid-month coverage tracking, and cost gating.
 */
#include "postgres.h"

#include "access/relation.h"
#include "catalog/pg_statistic.h"
#include "nodes/nodeFuncs.h"
#include "port/pg_bitutils.h"
#include "storage/bufmgr.h"
#include "utils/date.h"
#include "utils/datetime.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/syscache.h"

#include "agg/cost/derived_preagg.h"
#include "col/f2/agg/preagg_cost_hdr.h"
#include "col/f2/agg/preagg_lattice.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/agg/two_preagg.h"
#include "col/f2/agg/two_preagg_derived.h"
#include "col/f2/agg/two_preagg_shared_int.h"
#include "core/hash.h"
#include "core/horizon.h"
#include "core/memtrack.h"

static void
cov_add(SiftTwoCoverage *cov, uint64 part_gen, uint32 granule, uint32 arm_mask,
		bool whole_granule, const SiftPreaggMonthPlan *mp)
{
	MemoryContext old;
	SiftTwoGranCov *e;
	uint32		pos;

	if (cov == NULL)
		return;
	old = MemoryContextSwitchTo(cov->cx);
	if (cov->nentries == cov->cap)
	{
		const int	ncap = Max(cov->cap * 2, 16);

		cov->entries = cov->entries != NULL
			? repalloc_array(cov->entries, SiftTwoGranCov, ncap)
			: palloc_array(SiftTwoGranCov, ncap);
		cov->cap = ncap;
	}
	if (cov->ht == NULL || (uint32) (cov->nentries + 1) * 2 > cov->hmask + 1)
	{
		const uint32 hcap = pg_nextpower2_32(Max((uint32) (cov->nentries + 1) * 4, 16u));
		uint32	   *ht = palloc0_array(uint32, hcap);
		const uint32 mask = hcap - 1;

		for (int k = 0; k < cov->nentries; k++)
		{
			uint32		p = sift_two_cov_hash(cov->entries[k].part_gen, cov->entries[k].granule) & mask;

			while (ht[p] != 0)
				p = (p + 1) & mask;
			ht[p] = (uint32) (k + 1);
		}
		if (cov->ht != NULL)
			pfree(cov->ht);
		cov->ht = ht;
		cov->hmask = mask;
	}
	e = &cov->entries[cov->nentries];
	*e = (SiftTwoGranCov) {.part_gen = part_gen,.granule = granule,.arm_mask = arm_mask,.whole_granule = whole_granule};
	if (!whole_granule && mp != NULL && mp->nmonths > 0)
	{
		e->nmonths = (uint32) mp->nmonths;
		e->day_lo = palloc_array(int32, mp->nmonths);
		e->day_hi = palloc_array(int32, mp->nmonths);
		for (int m = 0; m < mp->nmonths; m++)
		{
			e->day_lo[m] = sift_pag_month_first_day(mp->months[m]);
			e->day_hi[m] = sift_pag_month_first_day(mp->months[m] + 1) - 1;
		}
		if (cov->date_leaf < 0)
			cov->date_leaf = mp->date_leaf;
	}
	pos = sift_two_cov_hash(part_gen, granule) & cov->hmask;
	while (cov->ht[pos] != 0)
		pos = (pos + 1) & cov->hmask;
	cov->ht[pos] = (uint32) (++cov->nentries);
	MemoryContextSwitchTo(old);
}

static bool
month_plans_equal(const TwoPreaggCtx *a, const TwoPreaggCtx *b)
{
	if (a->gran_partial != b->gran_partial)
		return false;
	if (!a->gran_partial)
		return true;
	if (a->mplan.date_leaf != b->mplan.date_leaf || a->mplan.nmonths != b->mplan.nmonths)
		return false;
	return memcmp(a->mplan.months, b->mplan.months, (Size) a->mplan.nmonths * sizeof(int32)) == 0;
}

static bool
shared_disable_deferred(TwoSharedScan *sh, bool any_partial)
{
	sh->deferred_stream = false;
	for (int k = 0; k < sh->narms; k++)
		sh->ctxs[k].allow_partial_month = false;
	if (any_partial || (sh->cov != NULL && sh->cov->any_uncovered))
	{
		sh->bailed_all = true;
		return false;
	}
	return true;
}

static void
shared_bail_paired(TwoSharedScan *sh, SiftTwoSharedArm *arms)
{
	for (int i = 0; i < sh->narms; i++)
	{
		const bool	bailed = (arms != NULL ? arms[i].bailed : sh->arm_bailed[i]);
		const SiftTwoExtPlan *ei = sh->ctxs[i].ext;

		if (!bailed || ei == NULL || (ei->pair_ok_grans == NULL && ei->pair_check_grans == NULL))
			continue;
		for (int j = 0; j < sh->narms; j++)
		{
			const SiftTwoExtPlan *ej = sh->ctxs[j].ext;

			if (j == i || ej == NULL)
				continue;
			if ((ei->pair_ok_grans != NULL && ej->pair_check_grans == ei->pair_ok_grans) ||
				(ei->pair_check_grans != NULL && ej->pair_ok_grans == ei->pair_check_grans))
			{
				if (arms != NULL)
					arms[j].bailed = true;
				else
					sh->arm_bailed[j] = true;
				sh->active[j] = false;
			}
		}
	}
}

static int
shared_recompute_active(const TwoSharedScan *sh, int *n_active_out, int *n_ok_out, uint64 *ok_mask_out)
{
	int			n_active = 0;
	int			first_ok = -1;
	uint64		ok_mask = 0;

	for (int i = 0; i < sh->narms; i++)
	{
		if (!sh->active[i])
			continue;
		n_active++;
		if (i < 64)
			ok_mask |= UINT64CONST(1) << i;
		if (first_ok < 0)
			first_ok = i;
	}
	if (n_active_out != NULL)
		*n_active_out = n_active;
	if (n_ok_out != NULL)
		*n_ok_out = n_active;
	*ok_mask_out = ok_mask;
	return first_ok;
}

static void
shared_record_cov(TwoSharedScan *sh, uint64 part_gen, uint32 granule, uint32 ok_mask, int first_ok)
{
	const bool	whole = !sh->ctxs[first_ok].gran_partial;

	cov_add(sh->cov, part_gen, granule, ok_mask, whole, whole ? NULL : &sh->ctxs[first_ok].mplan);
	sh->cov->any_covered = true;
	if (!whole)
	{
		sh->cov->any_uncovered = true;
		for (int i = 0; i < sh->narms; i++)
			if (sh->active[i])
				sh->arm_uncovered[i] = true;
	}
}

static bool
shared_try_whole_part(void *arg, const SiftF2GranOffer *o)
{
	TwoSharedScan *sh = arg;
	bool		all_ok = true;
	int			first_ok = -1;
	bool		same_cov = true;
	bool		any_partial = false;
	bool		any_data_rej = false;
	uint64		ok_mask = 0;

	if (sh->bailed_all)
		return false;
	two_preagg_shared_reset_cache(sh);
	for (int i = 0; i < sh->narms; i++)
	{
		if (!sh->active[i])
			continue;
		sh->ctxs[i].gran_data_rejected = false;
		if (two_preagg_try_granule(&sh->ctxs[i], o))
		{
			if (i < 64)
				ok_mask |= UINT64CONST(1) << i;
			if (first_ok < 0)
				first_ok = i;
			else if (!month_plans_equal(&sh->ctxs[first_ok], &sh->ctxs[i]))
				same_cov = false;
			any_partial |= sh->ctxs[i].gran_partial;
			two_preagg_shared_arm_whole_add(sh, i, o->desc->part_gen);
		}
		else
		{
			all_ok = false;
			if (sh->ctxs[i].gran_data_rejected)
				any_data_rej = true;
		}
	}
	if ((any_data_rej || (first_ok >= 0 && !all_ok)) &&
		sh->cov != NULL && sh->allow_bail_all && !sh->cov->any_covered)
	{
		if (first_ok < 0)
		{
			sh->bailed_all = true;
			return false;
		}
		all_ok = true;
		for (int i = 0; i < sh->narms; i++)
		{
			if (!sh->active[i])
				continue;
			if (sh->ctxs[i].gran_data_rejected ||
				!two_preagg_shared_arm_whole_done(sh, i, o->desc->part_gen))
			{
				sh->arm_bailed[i] = true;
				sh->active[i] = false;
			}
		}
		shared_bail_paired(sh, NULL);
		first_ok = shared_recompute_active(sh, NULL, NULL, &ok_mask);
		if (first_ok < 0)
		{
			sh->bailed_all = true;
			return false;
		}
		sh->lead_idx = first_ok;
	}
	two_preagg_shared_flush_all(sh);
	if (sh->deferred_stream && first_ok >= 0)
	{
		if (all_ok && same_cov)
			shared_record_cov(sh, o->desc->part_gen, UINT32_MAX, (uint32) ok_mask, first_ok);
		else if (!shared_disable_deferred(sh, any_partial))
			return false;
	}
	return all_ok;
}

static bool
shared_try_granule(void *arg, const SiftF2GranOffer *o)
{
	TwoSharedScan *sh = arg;
	bool		lead_ok = false;
	int			n_active = 0,
				n_ok = 0,
				first_ok = -1;
	bool		same_cov = true;
	bool		any_partial = false;
	bool		any_data_rej = false;
	uint64		ok_mask = 0;

	two_preagg_shared_reset_cache(sh);
	for (int i = 0; i < sh->narms; i++)
	{
		bool		ok;

		if (!sh->active[i])
			continue;
		n_active++;
		if (two_preagg_shared_arm_whole_done(sh, i, o->desc->part_gen))
		{
			sh->ctxs[i].gran_partial = false;
			ok = true;
		}
		else
		{
			sh->ctxs[i].gran_data_rejected = false;
			ok = two_preagg_try_granule(&sh->ctxs[i], o);
		}
		if (ok)
		{
			n_ok++;
			if (i < 64)
				ok_mask |= UINT64CONST(1) << i;
			if (first_ok < 0)
				first_ok = i;
			else if (!month_plans_equal(&sh->ctxs[first_ok], &sh->ctxs[i]))
				same_cov = false;
			any_partial |= sh->ctxs[i].gran_partial;
		}
		else if (sh->ctxs[i].gran_data_rejected)
			any_data_rej = true;
		if (i == sh->lead_idx)
			lead_ok = ok;
		else if (ok)
			two_preagg_gran_set_add(sh->served[i], o);
		else
			sh->missed[i] = true;
	}
	const bool	can_partial_cov = sh->deferred_stream && sh->cov != NULL &&
		!any_partial && sh->narms <= 32 && any_data_rej;

	if (!can_partial_cov && (any_data_rej || (n_ok > 0 && n_ok < n_active)) &&
		sh->cov != NULL && sh->allow_bail_all && !sh->cov->any_covered)
	{
		if (n_ok == 0)
		{
			sh->bailed_all = true;
			return false;
		}
		for (int i = 0; i < sh->narms; i++)
		{
			const bool	arm_ok = i < 64 ? ((ok_mask >> i) & 1) != 0 : (i == sh->lead_idx ? lead_ok : !sh->missed[i]);

			if (!sh->active[i])
				continue;
			if (sh->ctxs[i].gran_data_rejected || !arm_ok)
			{
				sh->arm_bailed[i] = true;
				sh->active[i] = false;
				sh->missed[i] = false;
				n_active--;
			}
		}
		shared_bail_paired(sh, NULL);
		first_ok = shared_recompute_active(sh, &n_active, &n_ok, &ok_mask);
		if (first_ok < 0)
		{
			sh->bailed_all = true;
			return false;
		}
		if (sh->arm_bailed[sh->lead_idx])
		{
			sh->lead_idx = first_ok;
			lead_ok = true;
		}
	}
	if (sh->deferred_stream)
	{
		if (n_ok == 0)
		{
			sh->cov->any_uncovered = true;
			for (int i = 0; i < sh->narms; i++)
				if (sh->active[i])
					sh->arm_uncovered[i] = true;
			return true;
		}
		if (n_ok == n_active && same_cov)
		{
			shared_record_cov(sh, o->desc->part_gen, o->g, (uint32) ok_mask, first_ok);
			return true;
		}
		if (!any_partial && sh->narms <= 32)
		{
			cov_add(sh->cov, o->desc->part_gen, o->g, (uint32) ok_mask, true, NULL);
			sh->cov->any_covered = true;
			sh->cov->any_uncovered = true;
			for (int i = 0; i < sh->narms; i++)
				if (sh->active[i] && (((ok_mask >> i) & 1) == 0))
					sh->arm_uncovered[i] = true;
			return true;
		}
		if (!shared_disable_deferred(sh, any_partial))
			return false;
	}
	return lead_ok;
}

typedef struct SharedProbeArg
{
	TwoSharedScan *sh;
	SiftTwoSharedArm *arms;
} SharedProbeArg;

static void
shared_probe_granule_cb(void *arg, const SiftF2GranOffer *o)
{
	SharedProbeArg *pa = arg;
	TwoSharedScan *sh = pa->sh;
	SiftTwoSharedArm *arms = pa->arms;
	const bool	no_emb = o->desc->level > 0 || !sift_f2_rel_has_embedded_preagg(o->rel);

	for (int i = 0; i < sh->narms; i++)
	{
		TwoPreaggCtx *ctx = &sh->ctxs[i];

		if (!sh->active[i])
			continue;
		two_preagg_probe_one(ctx, o, no_emb);
		if (arms[i].allow_bail && ctx->permanent_no_cube)
		{
			arms[i].bailed = true;
			sh->active[i] = false;
		}
	}
	shared_bail_paired(sh, arms);
	sh->lead_idx = -1;
	for (int i = 0; i < sh->narms; i++)
		if (sh->active[i])
		{
			sh->lead_idx = i;
			break;
		}
}

extern bool sift_f2_preagg_cohort_worth_stored(const SiftAggSpec *const *specs, int nspecs, double star_sel, double dead_probe_cost);

static void
shared_probe_cohort(TwoSharedScan *sh, SiftTwoSharedArm *arms, Snapshot snap)
{
	const UnRun *lead = sh->ctxs[0].u;
	bool		any_bail = false;
	SharedProbeArg pa = {.sh = sh,.arms = arms};

	sh->lead_idx = -1;
	for (int i = 0; i < sh->narms; i++)
	{
		sh->active[i] = !arms[i].bailed;
		if (sh->active[i])
		{
			if (sh->lead_idx < 0)
				sh->lead_idx = i;
			any_bail |= arms[i].allow_bail;
		}
	}
	if (!any_bail || sh->lead_idx < 0)
		return;
	sift_preagg_probe_first_granule(lead->vet.heap, lead->host, snap, shared_probe_granule_cb, &pa);
}

bool
sift_agg_unnest_two_level_multi(SiftTwoSharedArm *arms, int narms,
								Relation heap, Relation index, ScanKey keys, int nkeys,
								Snapshot snap, const struct SiftScopeRouter *router)
{
	UnRun	   *runs;
	TwoPreaggCtx *ctxs;
	TwoSharedScan sh = {0};
	volatile int n_init = 0;
	List	   *volatile cohort_stored = NIL;
	bool		ok = true;
	MemoryContext caller_cx = CurrentMemoryContext;
	MemoryContext sh_cx;

	if (narms < 1)
		return false;
	sh_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg two shared");
	runs = MemoryContextAllocAligned(sh_cx, (Size) narms * sizeof(UnRun), _Alignof(UnRun), MCXT_ALLOC_ZERO);
	ctxs = MemoryContextAllocAligned(sh_cx, (Size) narms * sizeof(TwoPreaggCtx), _Alignof(TwoPreaggCtx), MCXT_ALLOC_ZERO);
	sh.ctxs = ctxs;
	sh.narms = narms;
	sh.active = palloc0_array(bool, narms);
	sh.arm_bailed = palloc0_array(bool, narms);
	sh.arm_uncovered = palloc0_array(bool, narms);
	sh.missed = palloc0_array(bool, narms);
	sh.served = palloc0_array(struct TwoGranSet *, narms);
	sh.whole_gens = palloc0_array(uint64 *, narms);
	sh.whole_n = palloc0_array(int, narms);
	sh.whole_cap = palloc0_array(int, narms);
	sh.whole_ht = palloc0_array(uint32 *, narms);
	sh.whole_hmask = palloc0_array(uint32, narms);
	sh.cache_cx = sift_mem_allocset_create(sh_cx, "sift agg two shared payload");
	sh.span_cx = sift_mem_allocset_create(sh_cx, "sift agg two shared spans");
	sh.part_cx = sift_mem_allocset_create(sh_cx, "sift agg two shared parts");
	sh.cov = arms[0].cov;
	sh.deferred_stream = false;
	sh.allow_bail_all = true;
	for (int i = 0; i < narms; i++)
		sh.allow_bail_all &= arms[i].allow_bail;
	for (int i = 0; i < narms; i++)
		sh.served[i] = two_preagg_gran_set_new(sh_cx);

	PG_TRY();
	{
		const List **vetos = MemoryContextAlloc(sh_cx, (Size) narms * sizeof(*vetos));

		for (int i = 0; i < narms; i++)
			vetos[i] = arms[i].inner_spec->derived_list_veto;
		MemoryContextSwitchTo(sh_cx);
		cohort_stored = sift_preagg_stored_open_shared(heap, index != NULL ? index : heap,
													   arms[0].inner_spec->fact_quals,
													   arms[0].inner_spec->ext != NULL ? arms[0].inner_spec->ext->elem.group_leaf : -1,
													   vetos, narms);
		MemoryContextSwitchTo(caller_cx);
		for (int i = 0; i < narms; i++)
		{
			const SiftTwoExtPlan *ext = ((const SiftTwoExtPlan *) arms[i].plan)->magic == SIFT_TWO_EXT_MAGIC
				? (const SiftTwoExtPlan *) arms[i].plan : NULL;

			arms[i].used_fallback = false;
			arms[i].has_l0_overlay = false;
			arms[i].needs_stream = false;
			arms[i].handled = false;
			arms[i].bailed = false;
			if (!two_preagg_ctx_init(&ctxs[i], &runs[i], arms[i].outer_spec, arms[i].outer_group,
									 arms[i].plan, ext, arms[i].inner_spec, arms[i].inner_group,
									 heap, index, keys, nkeys, snap, router, arms[i].stats, arms[i].star,
									 cohort_stored, &sh))
			{
				ok = false;
				break;
			}
			ctxs[i].allow_partial_month = false;
			n_init = i + 1;
		}
		if (ok)
		{
			bool		any_viable = false;
			bool		needs_hybrid = false;

			for (int i = 0; i < narms; i++)
			{
				ctxs[i].allow_partial_month = arms[i].allow_partial;
				if (!two_preagg_prune_stored_static(&ctxs[i], index) && arms[i].allow_bail)
					arms[i].bailed = true;
				else
					any_viable = true;
			}
			if (!any_viable)
				ok = false;
			else if (sh.cov != NULL)
			{
				for (int i = 0; i < narms; i++)
					if (!arms[i].bailed && two_preagg_ctx_needs_hybrid_month(&ctxs[i]))
					{
						needs_hybrid = true;
						break;
					}
				sh.deferred_stream = needs_hybrid || narms > 1;
			}
			for (int i = 0; i < narms; i++)
				ctxs[i].allow_partial_month = needs_hybrid && arms[i].allow_partial;
		}
		/* a lone arm without hybrid runs directly here, reusing open star & preaggs */
		if (ok && narms == 1 && !sh.deferred_stream)
		{
			ctxs[0].shared = NULL;
			ok = two_preagg_pull(&ctxs[0], snap, &arms[0].used_fallback);
			if (ok)
				arms[0].handled = true;
			else
				arms[0].bailed = true;
		}
		else
		{
			if (ok)
				shared_probe_cohort(&sh, arms, snap);
			if (ok && sh.lead_idx < 0)
				ok = false;
			if (ok)
			{
				UnRun	   *lead = ctxs[sh.lead_idx].u;
				const SiftF2ExtBatch *b;
				SiftF2PullSpec lead_ps;
				TwoSlabArmMap *smap = MemoryContextAllocZero(sh_cx, (Size) narms * sizeof(TwoSlabArmMap));
				bool	   *slab_shared = MemoryContextAllocZero(sh_cx, (Size) narms * sizeof(bool));

				List	   *active_stored = NIL;

				for (int i = 0; i < narms; i++)
					if (sh.active[i])
					{
						ctxs[i].progress = (TwoPullProgress) {.grans0 = ctxs[i].u->stats->grans_preagg};
						foreach_ptr(SiftPreaggStored, s, ctxs[i].stored)
							active_stored = list_append_unique_ptr(active_stored, s);
					}
				if (active_stored != NIL &&
					(lead->star == NULL || (ctxs[sh.lead_idx].ext != NULL && ctxs[sh.lead_idx].ext->dead_left_dim < 0)))
					lead->ps.plan = sift_preagg_cover_parts(lead->vet.heap, lead->host, snap, lead->ps.router, active_stored,
															&lead->ps.skip_gens, &lead->ps.nskip_gens,
															shared_try_whole_part, &sh);
				if (sh.bailed_all)
				{
					for (int i = 0; i < narms; i++)
						arms[i].bailed = true;
					ok = false;
				}
				else
				{
					int			pull_idx = sh.lead_idx;

					lead = ctxs[pull_idx].u;
					lead->ps.gran_sink = shared_try_granule;
					lead->ps.gran_flush = two_preagg_shared_flush_all;
					lead->ps.gran_arg = &sh;
					lead->ps.gran_bail = sh.cov != NULL && sh.allow_bail_all ? &sh.bailed_all : NULL;
					lead_ps = lead->ps;
					two_preagg_prepare_slab_fanout(sh.ctxs, sh.active, sh.narms, pull_idx, sh_cx, &lead_ps, smap, slab_shared);
					SIFT_PREAGG_RSTAT(source_traversals);
					lead->pull = sift_f2_pull_begin(lead->host, snap, &lead_ps);
					while ((b = sift_f2_pull_next(lead->pull)) != NULL)
					{
						if (sh.lead_idx != pull_idx && sh.cov != NULL)
						{
							sh.deferred_stream = true;
							sh.cov->any_uncovered = true;
							for (int i = 0; i < narms; i++)
								if (sh.active[i])
									sh.arm_uncovered[i] = true;
							continue;
						}
						two_preagg_batch_flush(&ctxs[sh.lead_idx]);
						if (two_preagg_shared_can_bail(ctxs, sh.active, arms, narms, sh.lead_idx,
													   b->part != NULL && sh.cov != NULL && sh.allow_bail_all))
						{
							sift_f2_unnest_pull_end(lead);
							for (int i = 0; i < narms; i++)
								if (sh.active[i] && arms[i].allow_bail)
									arms[i].bailed = true;
							ok = false;
							break;
						}
						if (!arms[pull_idx].used_fallback && !arms[pull_idx].has_l0_overlay && lead->star != NULL)
						{
							sift_agg_star_open_raw(lead->star);
							sift_agg_star_attach(lead->star, lead->pipe);
						}
						if (b->part == NULL)
							arms[pull_idx].has_l0_overlay = true;
						else
						{
							ctxs[pull_idx].progress.used_fallback = true;
							arms[pull_idx].used_fallback = true;
						}
						sift_f2_unnest_batch(lead, b);
						if (b->part == NULL)
							two_preagg_fanout_slab_batch(sh.ctxs, sh.narms, pull_idx, arms, smap, slab_shared, b);
					}
					if (ok && sh.bailed_all)
					{
						sift_f2_unnest_pull_end(lead);
						for (int i = 0; i < narms; i++)
							arms[i].bailed = true;
						ok = false;
					}
				}
				if (ok)
				{
					two_preagg_shared_flush_all(&sh);
					sift_f2_unnest_pull_end(lead);
					if (sh.deferred_stream)
					{
						if (!sh.cov->any_covered && sh.cov->any_uncovered)
						{
							for (int i = 0; i < narms; i++)
								if (sh.active[i] && arms[i].allow_bail)
									arms[i].bailed = true;
							ok = false;
						}
						else
						{
							for (int i = 0; i < narms; i++)
							{
								if (sh.arm_bailed[i])
								{
									arms[i].bailed = true;
									arms[i].handled = false;
									arms[i].needs_stream = false;
								}
								else if (sh.active[i])
								{
									arms[i].handled = true;
									arms[i].needs_stream = sh.cov->any_uncovered && sh.arm_uncovered[i];
								}
							}
						}
					}
					else
						arms[sh.lead_idx].handled = true;
					for (int i = 0; i < narms; i++)
						if (sh.arm_bailed[i])
						{
							arms[i].bailed = true;
							arms[i].handled = false;
							arms[i].needs_stream = false;
						}
				}

				for (int i = 0; ok && !sh.deferred_stream && i < narms; i++)
				{
					if (!sh.active[i] || i == sh.lead_idx)
						continue;
					if (sh.missed[i])
					{
						UnRun	   *u = ctxs[i].u;

						u->ps.skip_gens = sh.whole_gens[i];
						u->ps.nskip_gens = sh.whole_n[i];
						u->ps.plan = sh.whole_n[i] > 0 ? lead->ps.plan : NULL;
						u->ps.gran_sink = two_preagg_gran_set_skip;
						u->ps.gran_flush = NULL;
						u->ps.gran_arg = sh.served[i];
						u->ps.skip_slabs = slab_shared[i];
						u->pull = sift_f2_pull_begin(u->host, snap, &u->ps);
						while ((b = sift_f2_pull_next(u->pull)) != NULL)
						{
							if (!arms[i].used_fallback && u->star != NULL)
							{
								sift_agg_star_open_raw(u->star);
								sift_agg_star_attach(u->star, u->pipe);
							}
							arms[i].used_fallback = true;
							sift_f2_unnest_batch(u, b);
						}
						sift_f2_unnest_pull_end(u);
					}
					arms[i].handled = true;
				}
			}
		}
	}
	PG_FINALLY();
	{
		MemoryContextSwitchTo(caller_cx);
		for (int i = n_init - 1; i >= 0; i--)
			two_preagg_ctx_finish(&ctxs[i]);
		for (int i = sh.npart_cache - 1; i >= 0; i--)
			if (sh.part_cache[i].derived != NULL)
			{
				sift_derived_list_unlock(sh.part_cache[i].derived);
				sift_derived_list_close(sh.part_cache[i].derived);
			}
		sift_derived_list_close_mvcc_cache(sh.mvcc_cache);
		sift_preagg_stored_close_list(cohort_stored);
		MemoryContextDelete(sh_cx);
	}
	PG_END_TRY();
	return ok;
}
