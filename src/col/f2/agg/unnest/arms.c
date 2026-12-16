/*
 * col/f2/agg/unnest/arms.c - the arms of a cohort that unnest the same index over one pull (agg/fuse/fuse.h): each arm sets up its run as it would alone, the pull reads the union of the
 * leaves (and key masks) they read, and every batch goes to every arm as a batch of its own columns. An arm whose group children do not fit the pull beside the others reads its own pull after the shared one.
 */
/* check-memory: allow-allocs every array here follows the arms of one cohort, not the rows of the table */
#include "postgres.h"

#include "miscadmin.h"

#include "agg/fuse/fuse.h"
#include "agg/scope/route.h"
#include "agg/star/run.h"
#include "col/f2/agg/map_preagg.h"
#include "col/f2/agg/unnest/int.h"
#include "col/f2/agg/unnest/run.h"
#include "col/f2/point_dir.h"
#include "col/f2/store/store.h"

/* Growable shared pull spec for fused arms */
typedef struct SharedSpec
{
	SiftF2PullSpec ps;
	SiftColPred *preds;
	SiftColPrune *zones;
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

static bool
same_pred_val(SiftColType type, SiftColOp op, const SiftColValue *a, const SiftColValue *b)
{
	if (a->isnull != b->isnull)
		return false;
	if (a->isnull)
		return true;
	if (op == SIFT_COLOP_JSON_TYPE || op == SIFT_COLOP_KEY_EXISTS)
		return a->v.i == b->v.i;
	if (type == SIFT_COLT_TEXT || type == SIFT_COLT_BYTEA)
		return a->len == b->len && (a->len == 0 || memcmp(a->v.s, b->v.s, a->len) == 0);
	if (type == SIFT_COLT_FLOAT4 || type == SIFT_COLT_FLOAT8)
		return memcmp(&a->v.f, &b->v.f, sizeof(double)) == 0;
	return a->v.i == b->v.i && a->lo == b->lo;
}

static bool
same_pred(const SiftColSchema *sch, const SiftColPred *a, const SiftColPred *b)
{
	SiftColType type;

	if (a->col != b->col || a->op != b->op || a->nvals != b->nvals || a->collid != b->collid || a->exc_pass != b->exc_pass)
		return false;
	if (a->nvals == 0)
		return true;
	if (a->op == SIFT_COLOP_SHAPE || a->op == SIFT_COLOP_ARR_OVERLAP || a->op == SIFT_COLOP_ARR_CONTAINS ||
		sch == NULL || a->col < 0 || a->col >= sch->ncols)
		return a->vals == b->vals;
	type = sch->cols[a->col].type;
	for (int i = 0; i < a->nvals; i++)
		if (!same_pred_val(type, a->op, &a->vals[i], &b->vals[i]))
			return false;
	return true;
}

typedef bool (*SameItemFn) (const SiftColSchema *sch, const void *a, const void *b);

static bool
item_in_arm(const SiftColSchema *sch, const void *item, const void *arm, int narm, size_t stride, SameItemFn same)
{
	const char *a = arm;

	for (int j = 0; j < narm; j++)
		if (same(sch, item, a + (size_t) j * stride))
			return true;
	return false;
}

static bool
same_pred_item(const SiftColSchema *sch, const void *a, const void *b)
{
	return same_pred(sch, a, b);
}

static void
intersect_preds(const SiftColSchema *sch, SharedSpec *sh, const SiftF2PullSpec *arm)
{
	int			n = 0;

	for (int i = 0; i < sh->ps.npred; i++)
		if (item_in_arm(sch, &sh->ps.pred[i], arm->pred, arm->npred, sizeof(*arm->pred), same_pred_item))
			sh->preds[n++] = sh->preds[i];
	sh->ps.npred = n;
}

static bool
same_prune(const SiftColSchema *sch, const SiftColPrune *a, const SiftColPrune *b)
{
	if (a->npreds != b->npreds || a->any != b->any || a->nkids != b->nkids ||
		a->range_head != b->range_head || a->range_type != b->range_type ||
		a->sip != b->sip || a->nset != b->nset || a->key_col != b->key_col)
		return false;
	if (a->nset > 0 && a->set != b->set &&
		(a->set == NULL || b->set == NULL || memcmp(a->set, b->set, a->nset * sizeof(int64)) != 0))
		return false;
	for (int i = 0; i < a->npreds; i++)
		if (!same_pred(sch, &a->preds[i], &b->preds[i]))
			return false;
	for (int i = 0; i < a->nkids; i++)
		if (!same_prune(sch, &a->kids[i], &b->kids[i]))
			return false;
	return true;
}

static bool
same_prune_item(const SiftColSchema *sch, const void *a, const void *b)
{
	return same_prune(sch, a, b);
}

static void
intersect_zones(const SiftColSchema *sch, SharedSpec *sh, const SiftF2PullSpec *arm)
{
	int			n = 0;

	for (int i = 0; i < sh->ps.nzones; i++)
		if (item_in_arm(sch, &sh->ps.zones[i], arm->zones, arm->nzones, sizeof(*arm->zones), same_prune_item))
			sh->zones[n++] = sh->zones[i];
	sh->ps.nzones = n;
}

/* the leaves of the run u added to the shared pull sh; false (sh unchanged) when a group's children do not fit */
static bool
union_arm(SharedSpec *sh, UnRun *u, ArmMap *m, const SiftColSchema *sch)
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
	intersect_preds(sch, sh, &u->ps);
	intersect_zones(sch, sh, &u->ps);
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
	const UnRun *u;
	const bool *alone;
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
		if ((!ctx->shared_preds && ctx->u[i].ps.npred > 0 && o->rows_pass) ||
			ctx->u[i].ps.npred != o->npreds)
		{
			arm_o = *o;
			arm_o.preds = ctx->u[i].ps.pred;
			arm_o.npreds = ctx->u[i].ps.npred;
			arm_o.zones = NULL;
			arm_o.exceptions = NULL;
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
	ArmsPreaggCtx ctx = {.n = n,.u = u,.alone = alone,.maps = maps,.skip_gens = skip_gens,.nskip_gens = nskip_gens,.served = served};
	const SiftColRel *rel = index != NULL ? sift_col_rel_private(index, CurrentMemoryContext) : NULL;
	const SiftColSchema *sch = rel != NULL ? rel->schema : NULL;

	for (int i = 0; i < n; i++)
	{
		ScanKey		keys = NULL;
		int			nkeys = 0;

		if (arms[i].star != NULL && index != NULL)
			keys = sift_agg_star_scan_keys(arms[i].star, index, NULL, 0, SIFT_POINT_MAX_VALUES, &nkeys);
		sift_f2_unnest_open(&u[i], arms[i].spec, arms[i].group, heap, index, keys, nkeys, snap, arms[i].stats, arms[i].star);
		if (u[i].where_empty)
		{
			alone[i] = true;
			continue;
		}
		sift_f2_unnest_xtest_open(&u[i]);
		maps[i] = sift_agg_map_preagg_begin(&u[i]);
		if (first_shared < 0 && u[i].ps.npred > 0)
		{
			sh.ps.npred = u[i].ps.npred;
			sh.preds = palloc_array(SiftColPred, sh.ps.npred);
			memcpy(sh.preds, u[i].ps.pred, sh.ps.npred * sizeof(SiftColPred));
			sh.ps.pred = sh.preds;
		}
		if (first_shared < 0 && u[i].ps.nzones > 0)
		{
			sh.ps.nzones = u[i].ps.nzones;
			sh.zones = palloc_array(SiftColPrune, sh.ps.nzones);
			memcpy(sh.zones, u[i].ps.zones, sh.ps.nzones * sizeof(SiftColPrune));
			sh.ps.zones = sh.zones;
		}
		alone[i] = !union_arm(&sh, &u[i], &m[i], sch);
		if (!alone[i] && first_shared < 0)
			first_shared = i;
	}
	for (int i = 0; i < n; i++)
	{
		if (alone[i])
			continue;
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
	if (first_shared >= 0)
	{
		if (any_map)
		{
			ctx.shared_preds = sh.ps.npred > 0;
			sh.ps.gran_sink = arms_try_granule;
			sh.ps.gran_arg = &ctx;
		}
		sh.ps.router = sift_agg_scope_router(arms[first_shared].spec);
		pull = sift_f2_pull_begin(index, snap, &sh.ps);
		for (int i = 0; i < n; i++)
			if (!alone[i])
				u[i].pull = pull;
		while ((b = sift_f2_pull_next(pull)) != NULL)
		{
			CHECK_FOR_INTERRUPTS();
			for (int i = 0; i < n; i++)
				if (!alone[i] && (!any_map || b->part == NULL || !arm_gran_served(&ctx, i, b->part->part_gen, b->granule)))
					sift_f2_unnest_batch(&u[i], arm_batch(&u[i], &m[i], b, &view));
		}
		sift_f2_unnest_count_grans(&u[first_shared], &(SiftF2PullStats) {0});
		sift_f2_pull_end(pull);
	}
	for (int i = 0; i < n; i++)
	{
		if (alone[i] && !u[i].where_empty)
			run_own_pull(&u[i], maps[i], snap);
		if (maps[i] != NULL)
			sift_agg_map_preagg_end(maps[i]);
		if (served[i].slots != NULL)
			pfree(served[i].slots);
		sift_f2_unnest_close(&u[i]);
	}
}
