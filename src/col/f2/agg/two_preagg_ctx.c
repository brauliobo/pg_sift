/*
 * col/f2/agg/two_preagg_ctx.c - Setup and teardown of a two-level post-cube re-aggregation run (col/f2/agg/two_preagg.c):
 * keys, aggregate classes, stored preaggregates, unnest and spine state of one statement.
 */
/* check-memory: allow-allocs every array here follows the keys and aggregates of one statement, not the rows of the table */
#include "postgres.h"

#include "col/f2/agg/two_preagg_derived.h"
#include "core/steps.h"

bool
two_preagg_ctx_init(TwoPreaggCtx *ctx, UnRun *u, const SiftAggSpec *outer_spec, SiftAggGroup *outer_group,
					const SiftTwoCellsPlan *plan, const SiftTwoExtPlan *ext, const SiftAggSpec *inner_spec,
					SiftAggGroup *inner_group, Relation heap, Relation index, ScanKey keys, int nkeys,
					Snapshot snap, const struct SiftScopeRouter *router, SiftAggScanStats *stats,
					struct SiftAggStarRun *star, List *shared_stored, TwoSharedScan *shared)
{
	*ctx = (TwoPreaggCtx) {0};
	if (inner_spec->ext->elem.group_leaf < 0 || !sift_agg_preagg_fn_ok(inner_spec->ext->elem.fn) || !sift_agg_group_takes_cells(outer_group))
		return false;
	for (int i = 0; i < outer_spec->nkeys; i++)
		if (plan->key_ecol[i] < 0 && i != plan->month_key_idx && sift_agg_key_generic(outer_spec, &outer_spec->key[i]) &&
			(ext == NULL || (ext->keys[i].kind != STWO_KEY_JEXPR && ext->keys[i].kind != STWO_KEY_DERIVE &&
							 ext->keys[i].kind != STWO_KEY_DIM && ext->keys[i].kind != STWO_KEY_SPINE &&
							 ext->keys[i].kind != STWO_KEY_CONST)))
			return false;
	sift_f2_unnest_open(u, inner_spec, inner_group, heap, index, keys, nkeys, snap, stats, star);
	if (u->where_empty || (inner_spec->ext->where != NIL && !u->where_preds) || !two_preagg_joins_ok(ctx, u, plan, ext))
	{
		u->star = NULL;
		sift_f2_unnest_close(u);
		return false;
	}
	ctx->u = u;
	ctx->outer_spec = outer_spec;
	ctx->outer_group = outer_group;
	ctx->plan = plan;
	ctx->ext = ext;
	ctx->inner_spec = inner_spec;
	ctx->shared = shared;
	if (!two_preagg_spine_init(ctx))
	{
		two_preagg_spine_close(ctx);
		u->star = NULL;
		sift_f2_unnest_close(u);
		return false;
	}
	ctx->range_dim = -1;
	ctx->range_leaf = -1;
	ctx->month_leaf = two_preagg_find_month_leaf(u, ext);
	if (ext != NULL && ext->has_month && (ext->month_shifted || ext->month_unit != SIFT_MUNIT_MONTH))
	{
		ctx->cal_stride = sift_agg_month_unit_stride(ext->month_unit);
		ctx->cal_typid = DATEOID;
		ctx->cal_date_source = true;
	}
	else
		for (int i = 0; i < inner_spec->nkeys; i++)
		{
			const SiftAggBin *bin = sift_agg_key_bin(inner_spec, i);

			if (bin != NULL)
			{
				ctx->cal_stride = bin->stride_us;
				ctx->cal_typid = inner_spec->key[i].typid;
				ctx->cal_date_source = bin->date_source;
				break;
			}
		}
	for (int d = 0; d < u->x->ndims; d++)
		if (u->x->dim[d].mode == SAGG_J_RANGE_SMALL)
		{
			ctx->range_dim = d;
			ctx->range_leaf = u->cols[u->pipe->fslot[d][0]].leaf;
			break;
		}
	if (u->ps.npred > 0)
		ctx->psets = sift_f2_pred_sets_new(CurrentMemoryContext, u->ps.npred);
	for (int c = 0; c < u->nel; c++)
		ctx->ev[c] = two_preagg_scratch_vec(u->st[0].etype[c]);
	for (int i = 0; i < outer_spec->nkeys; i++)
	{
		const int	c = plan->key_ecol[i];
		const uint8 kind = ext != NULL ? ext->keys[i].kind : STWO_KEY_NONE;

		ctx->rpay[i] = -1;
		if (i == plan->month_key_idx ||
			(ext != NULL && kind != STWO_KEY_NONE && kind != STWO_KEY_ELEM && kind != STWO_KEY_RDIM_PAY))
			two_preagg_alloc_key_vec(ctx, i, outer_spec->key[i].typid);
		else if (c < 0)
		{
			const int	pay = -1 - c;
			const SiftStarDim *dim = u->pipe->dim[ctx->range_dim];
			const SiftVecType vt = sift_agg_preagg_star_vec_type(dim, pay);

			ctx->rpay[i] = pay;
			ctx->rvalid[i] = palloc0(SIFT_VEC_WORDS * sizeof(uint64));
			ctx->rvec[i] = (SiftVec) {
				.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * sift_gather_width(vt) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
				.valid = ctx->rvalid[i],
				.dense = true,
				.type = vt
			};
			ctx->keyvec[i] = &ctx->rvec[i];
		}
		else if (sift_agg_class(outer_spec->key[i].typid) == SAGG_C_I32 && ctx->ev[c].type == SVEC_I64)
			two_preagg_alloc_key_vec(ctx, i, outer_spec->key[i].typid);
		else
			ctx->keyvec[i] = &ctx->ev[c];
	}
	two_preagg_const_keys(ctx);
	ctx->dv = (SiftVec) {
		.data = MemoryContextAllocAligned(CurrentMemoryContext, SIFT_VEC_LEN * Max(sizeof(SiftStrView), sizeof(int64)) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, 0),
		.all_valid = true,
		.dense = true
	};
	ctx->argvec = palloc0(Max(sift_agg_spec_nvec(outer_spec), 1) * sizeof(SiftVec *));
	ctx->acc = palloc(SIFT_VEC_LEN * outer_spec->naggs * sizeof(AggAcc));
	ctx->pcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg two preagg part");
	ctx->part_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg two preagg base");
	ctx->payload_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg two preagg payload");
	ctx->gcx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg two preagg batch");
	ctx->gran_scratch_cx = sift_mem_allocset_create(ctx->gcx, "sift agg two preagg granule");
	u->ps.router = router;
	sift_mem_init(&ctx->validation_mem, "sift lookup validation", CurrentMemoryContext, true, SIFT_BUDGET_WORK_MEM, 1, 1);
	ctx->list_bind = sift_palloc0_aligned(SiftDerivedListBindCtx, 1);
	*ctx->list_bind = (SiftDerivedListBindCtx) {
		.u = ctx->u,
		.ext = ctx->ext,
		.cache_cx = ctx->gcx,
		.validation_mem = &ctx->validation_mem
	};
	if (shared != NULL || shared_stored != NIL)
	{
		bool		noted = false;

		SIFT_LINEAR_WALK(w, list_length(shared_stored));
		foreach_ptr(SiftPreaggStored, s, shared_stored)
		{
			SIFT_WALK_STEP(w);
			if (!sift_preagg_stored_oid_allowed(RelationGetRelid(s->index), ctx->inner_spec->derived_list_veto))
				continue;
			ctx->stored = lappend(ctx->stored, s);
			ctx->stored_granules |= s->granularity == SIFT_PREAGG_GRANULE;
			if (s->attached)
				SIFT_PREAGG_RSTAT(stored_reuses);
			else if (!noted)
			{
				sift_preagg_stored_note_open(s);
				noted = true;
			}
			else
				s->open_noted = true;
			s->attached = true;
		}
		two_preagg_sort_stored(ctx);
		ctx->stored_shared = true;
	}
	else
		two_preagg_open_stored(ctx);
	two_preagg_batch_init(ctx);
	u->ps.gran_sink = two_preagg_try_granule;
	u->ps.gran_flush = two_preagg_batch_flush;
	u->ps.gran_arg = ctx;
	return true;
}

void
two_preagg_ctx_finish(TwoPreaggCtx *ctx)
{
	two_preagg_close_stored(ctx);
	sift_mem_end(&ctx->validation_mem);
	MemoryContextDelete(ctx->payload_cx);
	MemoryContextDelete(ctx->part_cx);
	MemoryContextDelete(ctx->pcx);
	MemoryContextDelete(ctx->gcx);
	two_preagg_spine_close(ctx);
	ctx->u->star = NULL;
	sift_f2_unnest_close(ctx->u);
}
