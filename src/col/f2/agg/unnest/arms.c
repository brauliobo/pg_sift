/*
 * col/f2/agg/unnest/arms.c - the arms of a cohort that unnest the same index over one pull (agg/fuse/fuse.h): each arm sets up its run as it would alone, the pull reads the union of the
 * leaves (and key masks) they read, and every batch goes to every arm as a batch of its own columns. An arm whose group children do not fit the pull beside the others reads its own pull after the shared one.
 */
/* check-memory: allow-allocs every array here follows the arms of one cohort, not the rows of the table */
#include "postgres.h"

#include "miscadmin.h"

#include "agg/fuse/fuse.h"
#include "agg/scope/route.h"
#include "col/f2/agg/map_preagg.h"
#include "col/f2/agg/unnest/int.h"
#include "col/f2/agg/unnest/run.h"

/* Growable shared pull spec for fused arms */
typedef struct SharedSpec
{
	SiftF2PullSpec ps;
	int			col_cap;
	int			mask_cap;
	int			grp_cap;
} SharedSpec;

/* Where the leaves of an arm are in the shared pull */
typedef struct ArmMap
{
	int		   *mask;
	int			ngroups;
	int		   *group;
	int			(*child)[SIFT_F2_PULL_MAX_CHILD];
	SiftVec	   *col;
	SiftVexprMaskIn *masks;
	SiftF2ElemStream *elem;
} ArmMap;

static bool
same_col(const SiftF2PullCol *a, const SiftF2PullCol *b)
{
	return a->leaf == b->leaf && a->type == b->type && a->scale == b->scale && a->kind == b->kind && a->int_bits == b->int_bits && a->null_raises == b->null_raises && a->nan == b->nan;
}

/* one array the pull reads the same way for both: its leaf, as an image or a leaf of lengths, absent arrays empty or not */
static bool
same_group(const SiftF2PullGroup *a, const SiftF2PullGroup *b)
{
	return a->leaf == b->leaf && a->image == b->image && a->absent_empty == b->absent_empty;
}

static int
union_col(SharedSpec *sh, const SiftF2PullCol *c)
{
	SiftF2PullSpec *ps = &sh->ps;

	for (int i = 0; i < ps->ncols; i++)
		if (same_col(&ps->col[i], c))
			return i;
	if (ps->ncols == sh->col_cap)
	{
		const int	cap = sh->col_cap == 0 ? 16 : sh->col_cap * 2;

		ps->col = ps->col == NULL ? palloc0(cap * sizeof(SiftF2PullCol)) : repalloc0(ps->col, sh->col_cap * sizeof(SiftF2PullCol), cap * sizeof(SiftF2PullCol));
		sh->col_cap = cap;
	}
	ps->col[ps->ncols] = *c;
	return ps->ncols++;
}

static int
union_child(SiftF2PullCol *cols, int *n, const SiftF2PullCol *c)
{
	for (int i = 0; i < *n; i++)
		if (same_col(&cols[i], c))
			return i;
	if (*n == SIFT_F2_PULL_MAX_CHILD)
		return -1;
	cols[*n] = *c;
	return (*n)++;
}

static int
union_mask(SharedSpec *sh, int leaf)
{
	SiftF2PullSpec *ps = &sh->ps;

	for (int i = 0; i < ps->nmasks; i++)
		if (ps->mask[i].leaf == leaf)
			return i;
	if (ps->nmasks == sh->mask_cap)
	{
		const int	cap = sh->mask_cap == 0 ? 16 : sh->mask_cap * 2;

		ps->mask = ps->mask == NULL ? palloc0(cap * sizeof(SiftF2PullMask)) : repalloc0(ps->mask, sh->mask_cap * sizeof(SiftF2PullMask), cap * sizeof(SiftF2PullMask));
		sh->mask_cap = cap;
	}
	ps->mask[ps->nmasks].leaf = leaf;
	return ps->nmasks++;
}

/* Check whether adding every group of arm u to sh stays within SIFT_F2_PULL_MAX_CHILD children per group */
static bool
groups_fit(const SiftF2PullSpec *ps, const SiftF2PullSpec *arm)
{
	for (int g = 0; g < arm->ngroups; g++)
	{
		const SiftF2PullGroup *ag = &arm->group[g];
		int			k;

		for (k = 0; k < ps->ngroups && !same_group(&ps->group[k], ag); k++)
			;
		if (k < ps->ngroups)
		{
			SiftF2PullGroup tmp = ps->group[k];

			for (int c = 0; c < ag->nchild; c++)
				if (union_child(tmp.child, &tmp.nchild, &ag->child[c]) < 0)
					return false;
		}
	}
	return true;
}

static void
union_group(SharedSpec *sh, const SiftF2PullGroup *g, int *at, int *child)
{
	SiftF2PullSpec *ps = &sh->ps;
	int			k;

	for (k = 0; k < ps->ngroups && !same_group(&ps->group[k], g); k++)
		;
	if (k == ps->ngroups)
	{
		if (ps->ngroups == sh->grp_cap)
		{
			const int	cap = sh->grp_cap == 0 ? 4 : sh->grp_cap * 2;

			ps->group = ps->group == NULL ? palloc0(cap * sizeof(SiftF2PullGroup)) : repalloc0(ps->group, sh->grp_cap * sizeof(SiftF2PullGroup), cap * sizeof(SiftF2PullGroup));
			sh->grp_cap = cap;
		}
		ps->group[k] = (SiftF2PullGroup) {.leaf = g->leaf,.image = g->image,.absent_empty = g->absent_empty};
		ps->ngroups = k + 1;
	}
	*at = k;
	for (int c = 0; c < g->nchild; c++)
	{
		child[c] = union_child(ps->group[k].child, &ps->group[k].nchild, &g->child[c]);
		SIFT_INVARIANT(child[c] >= 0, "group child capacity verified before union");
	}
}

/* the leaves of the run u added to the shared pull sh; false (sh unchanged) when a group's children do not fit */
static bool
union_arm(SharedSpec *sh, UnRun *u, ArmMap *m)
{
	if (!groups_fit(&sh->ps, &u->ps))
		return false;
	if (u->ps.ncols > 0)
		m->col = palloc0(u->ps.ncols * sizeof(SiftVec));
	if (u->ps.nmasks > 0)
	{
		m->mask = palloc0(u->ps.nmasks * sizeof(int));
		m->masks = palloc0(u->ps.nmasks * sizeof(SiftVexprMaskIn));
	}
	m->ngroups = u->ps.ngroups;
	if (m->ngroups > 0)
	{
		m->group = palloc0(m->ngroups * sizeof(int));
		m->child = palloc0(m->ngroups * sizeof(*m->child));
		m->elem = palloc0(m->ngroups * sizeof(SiftF2ElemStream));
	}
	for (int i = 0; i < u->ps.ncols; i++)
		u->pcol[i] = union_col(sh, &u->ps.col[i]);
	for (int k = 0; k < u->ps.nmasks; k++)
		m->mask[k] = union_mask(sh, u->ps.mask[k].leaf);
	for (int g = 0; g < u->ps.ngroups; g++)
		union_group(sh, &u->ps.group[g], &m->group[g], m->child[g]);
	if (sh->ps.npred != u->ps.npred || (sh->ps.npred > 0 && memcmp(sh->ps.pred, u->ps.pred, sh->ps.npred * sizeof(SiftColPred)) != 0))
		sh->ps.npred = 0;
	return true;
}

/* the batch b of the shared pull as the batch of the arm: its columns and element streams in its own order */
static const SiftF2ExtBatch *
arm_batch(const UnRun *u, ArmMap *m, const SiftF2ExtBatch *b, SiftF2ExtBatch *out)
{
	*out = *b;
	for (int i = 0; i < u->ps.ncols; i++)
		m->col[i] = b->col[u->pcol[i]];
	for (int k = 0; k < u->ps.nmasks; k++)
		m->masks[k] = b->masks[m->mask[k]];
	for (int g = 0; g < m->ngroups; g++)
	{
		const SiftF2ElemStream *src = &b->elem[m->group[g]];

		m->elem[g] = *src;
		for (int c = 0; c < u->ps.group[g].nchild; c++)
		{
			m->elem[g].child_data[c] = src->child_data[m->child[g][c]];
			m->elem[g].child_valid[c] = src->child_valid[m->child[g][c]];
			m->elem[g].child_type[c] = src->child_type[m->child[g][c]];
			m->elem[g].child_dict[c] = src->child_dict[m->child[g][c]];
		}
	}
	out->col = m->col;
	out->masks = m->masks;
	out->elem = m->ngroups > 0 ? m->elem : NULL;
	return out;
}

typedef struct ArmGranKey
{
	uint64		gen;
	uint32		g;
	bool		used;
} ArmGranKey;

typedef struct ArmGranSet
{
	ArmGranKey *slots;
	uint32		cap;
	uint32		n;
} ArmGranSet;

static uint32
gran_hash(uint64 gen, uint32 g)
{
	uint64		h = gen ^ ((uint64) g * UINT64CONST(0x9e3779b97f4a7c15));

	h ^= h >> 30;
	h *= UINT64CONST(0xbf58476d1ce4e5b9);
	h ^= h >> 27;
	return (uint32) h;
}

static void
arm_gset_add(ArmGranSet *set, uint64 gen, uint32 g)
{
	if (set->n * 2 >= set->cap)
	{
		const uint32 ncap = set->cap == 0 ? 64 : set->cap * 2;
		ArmGranKey *nslots = palloc0_array(ArmGranKey, ncap);

		for (uint32 i = 0; i < set->cap; i++)
		{
			if (!set->slots[i].used)
				continue;
			{
				uint32		pos = gran_hash(set->slots[i].gen, set->slots[i].g) & (ncap - 1);

				while (nslots[pos].used)
					pos = (pos + 1) & (ncap - 1);
				nslots[pos] = set->slots[i];
			}
		}
		if (set->slots != NULL)
			pfree(set->slots);
		set->slots = nslots;
		set->cap = ncap;
	}
	{
		uint32		pos = gran_hash(gen, g) & (set->cap - 1);

		while (set->slots[pos].used)
		{
			if (set->slots[pos].gen == gen && set->slots[pos].g == g)
				return;
			pos = (pos + 1) & (set->cap - 1);
		}
		set->slots[pos] = (ArmGranKey) {.gen = gen,.g = g,.used = true};
		set->n++;
	}
}

static bool
arm_gset_has(const ArmGranSet *set, uint64 gen, uint32 g)
{
	uint32		pos;

	if (set->cap == 0)
		return false;
	pos = gran_hash(gen, g) & (set->cap - 1);
	while (set->slots[pos].used)
	{
		if (set->slots[pos].gen == gen && set->slots[pos].g == g)
			return true;
		pos = (pos + 1) & (set->cap - 1);
	}
	return false;
}

static bool
arm_gen_in_list(const uint64 *gens, int n, uint64 gen)
{
	for (int i = 0; i < n; i++)
	{
		if (gens[i] == gen)
			return true;
		if (gens[i] > gen)
			break;
	}
	return false;
}

typedef struct ArmsPreaggCtx
{
	int			n;
	const bool *alone;
	const UnRun *u;
	SiftAggMapPreagg **maps;
	const uint64 **skip_gens;
	const int  *nskip_gens;
	ArmGranSet *served;
	bool		shared_preds;
} ArmsPreaggCtx;

static bool
arm_gran_served(const ArmsPreaggCtx *ctx, int i, uint64 gen, uint32 g)
{
	return (ctx->nskip_gens[i] > 0 && arm_gen_in_list(ctx->skip_gens[i], ctx->nskip_gens[i], gen)) ||
		arm_gset_has(&ctx->served[i], gen, g);
}

static bool
arms_try_granule(void *arg, const SiftF2GranOffer *o)
{
	ArmsPreaggCtx *ctx = (ArmsPreaggCtx *) arg;
	bool		all_done = true;

	for (int i = 0; i < ctx->n; i++)
	{
		SiftF2GranOffer arm_o;
		const SiftF2GranOffer *offer = o;

		if (ctx->alone[i])
			continue;
		if (ctx->maps[i] == NULL)
		{
			all_done = false;
			continue;
		}
		if (ctx->nskip_gens[i] > 0 && arm_gen_in_list(ctx->skip_gens[i], ctx->nskip_gens[i], o->desc->part_gen))
			continue;
		if (!ctx->shared_preds && ctx->u[i].ps.npred > 0 && o->rows_pass)
		{
			arm_o = *o;
			arm_o.rows_pass = false;
			offer = &arm_o;
		}
		if (sift_agg_map_preagg_try_granule(ctx->maps[i], offer))
			arm_gset_add(&ctx->served[i], o->desc->part_gen, o->g);
		else
			all_done = false;
	}
	return all_done;
}

static void
run_own_pull(UnRun *u, SiftAggMapPreagg *map, Snapshot snap)
{
	const SiftF2ExtBatch *b;

	if (map != NULL)
		u->ps.plan = sift_agg_map_preagg_cover(map, snap, &u->ps.skip_gens, &u->ps.nskip_gens);
	u->ps.gran_sink = map != NULL ? sift_agg_map_preagg_try_granule : NULL;
	u->ps.gran_arg = map;
	u->pull = sift_f2_pull_begin(u->host, snap, &u->ps);
	while ((b = sift_f2_pull_next(u->pull)) != NULL)
	{
		CHECK_FOR_INTERRUPTS();
		sift_f2_unnest_batch(u, b);
	}
	sift_f2_unnest_pull_end(u);
}

void
sift_agg_unnest_run_arms(SiftAggFuseCohort *cohort, const SiftAggScanArm *arms, Relation heap, Relation index, Snapshot snap, bool *alone)
{
	const int	n = cohort->narms;
	UnRun	   *u = sift_palloc0_aligned(UnRun, n);
	ArmMap	   *m = palloc0(n * sizeof(ArmMap));
	SiftAggMapPreagg **maps = palloc0_array(SiftAggMapPreagg *, n);
	const uint64 **skip_gens = palloc0_array(const uint64 *, n);
	int		   *nskip_gens = palloc0_array(int, n);
	ArmGranSet *served = palloc0_array(ArmGranSet, n);
	SharedSpec	sh = {0};
	SiftF2Pull *pull;
	const SiftF2ExtBatch *b;
	SiftF2ExtBatch view;
	bool		any_map = false;
	bool		all_skip = true;
	const struct SiftPlanSnapshot *shared_plan = NULL;
	int			first_shared = -1;
	ArmsPreaggCtx ctx = {.n = n,.alone = alone,.u = u,.maps = maps,.skip_gens = skip_gens,.nskip_gens = nskip_gens,.served = served};

	for (int i = 0; i < n; i++)
	{
		sift_f2_unnest_open(&u[i], arms[i].spec, arms[i].group, heap, index, NULL, 0, snap, arms[i].stats, arms[i].star);
		sift_f2_unnest_xtest_open(&u[i]);
		maps[i] = sift_agg_map_preagg_begin(&u[i]);
		if (i == 0)
		{
			sh.ps.npred = u[0].ps.npred;
			sh.ps.pred = u[0].ps.pred;
		}
		alone[i] = !union_arm(&sh, &u[i], &m[i]);
	}
	for (int i = 0; i < n; i++)
	{
		if (alone[i])
			continue;
		if (first_shared < 0)
			first_shared = i;
		if (maps[i] != NULL)
		{
			const struct SiftPlanSnapshot *plan = sift_agg_map_preagg_cover(maps[i], snap, &skip_gens[i], &nskip_gens[i]);

			any_map = true;
			if (shared_plan == NULL && plan != NULL)
				shared_plan = plan;
			if (nskip_gens[i] == 0)
				all_skip = false;
		}
		else
			all_skip = false;
	}
	if (all_skip && first_shared >= 0 && shared_plan != NULL)
	{
		uint64	   *common = palloc_array(uint64, nskip_gens[first_shared]);
		int			ncommon = 0;

		for (int k = 0; k < nskip_gens[first_shared]; k++)
		{
			const uint64 gen = skip_gens[first_shared][k];
			bool		ok = true;

			for (int i = 0; i < n; i++)
				if (!alone[i] && i != first_shared && !arm_gen_in_list(skip_gens[i], nskip_gens[i], gen))
				{
					ok = false;
					break;
				}
			if (ok)
				common[ncommon++] = gen;
		}
		if (ncommon > 0)
		{
			sh.ps.plan = shared_plan;
			sh.ps.skip_gens = common;
			sh.ps.nskip_gens = ncommon;
		}
	}
	if (any_map)
	{
		ctx.shared_preds = sh.ps.npred > 0;
		sh.ps.gran_sink = arms_try_granule;
		sh.ps.gran_arg = &ctx;
	}
	sh.ps.router = sift_agg_scope_router(arms[0].spec);
	pull = sift_f2_pull_begin(index, snap, &sh.ps);
	for (int i = 0; i < n; i++)
		u[i].pull = pull;
	while ((b = sift_f2_pull_next(pull)) != NULL)
	{
		CHECK_FOR_INTERRUPTS();
		for (int i = 0; i < n; i++)
			if (!alone[i] && (!any_map || b->part == NULL || !arm_gran_served(&ctx, i, b->part->part_gen, b->granule)))
				sift_f2_unnest_batch(&u[i], arm_batch(&u[i], &m[i], b, &view));
	}
	sift_f2_pull_end(pull);
	for (int i = 0; i < n; i++)
	{
		if (alone[i])
			run_own_pull(&u[i], maps[i], snap);
		if (maps[i] != NULL)
			sift_agg_map_preagg_end(maps[i]);
		if (served[i].slots != NULL)
			pfree(served[i].slots);
		sift_f2_unnest_close(&u[i]);
	}
}
