/*
 * agg/scope/ffi.h - Inline PG AST/Relids packing helpers for
 * `src/host_pg/agg_plan_pg_scope.c`.
 */
#ifndef SIFT_AGG_SCOPE_FFI_H
#define SIFT_AGG_SCOPE_FFI_H

#include "postgres.h"
#include "optimizer/optimizer.h"
#include "agg/scope/scope.h"

typedef struct SiftRsRtiSpan
{
	uint32		off;
	uint32		len;
} SiftRsRtiSpan;

typedef struct SiftRsSpecialJoin
{
	int			jointype;
	uint32		ojrelid;
	SiftRsRtiSpan min_lh;
	SiftRsRtiSpan syn_lh;
	SiftRsRtiSpan min_rh;
	SiftRsRtiSpan syn_rh;
} SiftRsSpecialJoin;

typedef struct SiftScopeRtiPool
{
	uint32	   *data;
	int			len;
	int			cap;
} SiftScopeRtiPool;

static inline SiftRsRtiSpan
sift_scope_rti_pool_add(SiftScopeRtiPool *pool, const Bitmapset *bms)
{
	SiftRsRtiSpan sp = {(uint32) pool->len, 0};
	int			r = -1;

	while ((r = bms_next_member(bms, r)) >= 0)
	{
		if (pool->len == pool->cap)
		{
			pool->cap = pool->cap == 0 ? 32 : pool->cap * 2;
			pool->data = pool->data ? repalloc_array(pool->data, uint32, pool->cap) : palloc_array(uint32, pool->cap);
		}
		pool->data[pool->len++] = (uint32) r;
		sp.len++;
	}
	return sp;
}

static inline SiftRsSpecialJoin *
sift_scope_pack_sjs(const List *join_info_list, SiftScopeRtiPool *pool, int *nsjs_out)
{
	const int	n = list_length(join_info_list);
	SiftRsSpecialJoin *sjs = n > 0 ? palloc_array(SiftRsSpecialJoin, n) : NULL;
	int			i = 0;

	foreach_node(SpecialJoinInfo, sj, join_info_list)
	{
		sjs[i++] = (SiftRsSpecialJoin) {
			.jointype = (int) sj->jointype,
			.ojrelid = (uint32) sj->ojrelid,
			.min_lh = sift_scope_rti_pool_add(pool, sj->min_lefthand),
			.syn_lh = sift_scope_rti_pool_add(pool, sj->syn_lefthand),
			.min_rh = sift_scope_rti_pool_add(pool, sj->min_righthand),
			.syn_rh = sift_scope_rti_pool_add(pool, sj->syn_righthand),
		};
	}
	*nsjs_out = n;
	return sjs;
}

static inline bool
sift_scope_rel_has_placeholder(const PlannerInfo *root, Index relid)
{
	foreach_node(PlaceHolderInfo, ph, root->placeholder_list)
		if (bms_is_member(relid, ph->ph_eval_at) || bms_is_member(relid, ph->ph_var->phrels))
			return true;
	return false;
}

static inline Relids
sift_scope_base_expr_varnos(PlannerInfo *root, Node *n)
{
	Relids		vnos = pull_varnos(root, n);
	Relids		base = root != NULL ? bms_intersect(vnos, root->all_baserels) : bms_copy(vnos);

	bms_free(vnos);
	return base;
}

#endif							/* SIFT_AGG_SCOPE_FFI_H */
