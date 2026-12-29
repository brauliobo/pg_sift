/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
/* check-memory: allow-allocs statement/planner/scan leaf primitives only */
/* check-memory: allow-allocs statement-scoped leaf primitives only */
#include "postgres.h"
#include "postgres/pg_exec_group.h"
#include "postgres/ffi.h"
typedef struct TgvPairElemMap {
	int ncols, map[SIFT_AGG_XELEM_COLS];
	bool ok;
} TgvPairElemMap;
#define sift_tgv_two_next ((TupleTableSlot *(*)(ScanState *ss)) sift_vtbl_agg_exec_host_pg[182])
void * sift_tgv_two_state_tail(void *st) { return (void *)&((TwoState *)st)->spec; }
typedef struct TgvParamMap {
	int n, from[16], to[16];
} TgvParamMap;
static Node * tgv_remap_params_m(Node *n, const TgvParamMap *pmap) {
	if (!n)
		return NULL;
	if (IsA(n, Param)) {
		Param *p = (Param *)copyObject(n);
		if (p->paramkind == PARAM_EXEC) {
			for (int i = pmap->n - 1; i >= 0; i--) {
				if (p->paramid == pmap->from[i]) {
					p->paramid = pmap->to[i];
					break;
				}
			}
		}
		return (Node *)p;
	}
	if (IsA(n, RangeTblFunction)) {
		RangeTblFunction *rt = (RangeTblFunction *)copyObject(n);
		rt->funcexpr = tgv_remap_params_m(rt->funcexpr, pmap);
		if (rt->funcparams) {
			Bitmapset *remapped = NULL;
			int x = -1;
			while ((x = bms_next_member(rt->funcparams, x)) >= 0) {
				int mapped = x;
				for (int i = pmap->n - 1; i >= 0; i--) {
					if (x == pmap->from[i]) {
						mapped = pmap->to[i];
						break;
					}
				}
				remapped = bms_add_member(remapped, mapped);
			}
			rt->funcparams = remapped;
		}
		return (Node *)rt;
	}
	return expression_tree_mutator(n, tgv_remap_params_m, (void *)pmap);
}
static bool tgv_same_pe(const Node *a, Index ra, const Node *b, Index rb, const TgvParamMap *pmap) {
	Node *m;
	if (a == b)
		return true;
	if (!a || !b)
		return false;
	if (ra == rb && (!pmap || pmap->n == 0))
		return equal(a, b);
	m = (pmap && pmap->n > 0) ? tgv_remap_params_m(unconstify(Node *, a), pmap)
							  : copyObject(unconstify(Node *, a));
	if (ra != rb)
		ChangeVarNodes(m, ra, rb, 0);
	return equal(m, b);
}
static bool tgv_same_dim_plan_ex(EState *es, const Plan *a, const Plan *b, const TgvParamMap *pmap)
{
	if (a == b)
		return true;
	if (!a || !b || nodeTag(a) != nodeTag(b))
		return false;
	if (IsA(a, CteScan))
		return ((const CteScan *)a)->ctePlanId == ((const CteScan *)b)->ctePlanId &&
			   tgv_same_pe((const Node *)a->qual, ((const Scan *)a)->scanrelid, (const Node *)b->qual,
						   ((const Scan *)b)->scanrelid, pmap);
	if (IsA(a, SeqScan) || IsA(a, IndexScan) || IsA(a, IndexOnlyScan) || IsA(a, BitmapHeapScan) || IsA(a, BitmapIndexScan)) {
		const Scan *sa = (const Scan *)a, *sb = (const Scan *)b;
		if (rt_fetch(sa->scanrelid, es->es_range_table)->relid != rt_fetch(sb->scanrelid, es->es_range_table)->relid)
			return false;
		if (!IsA(a, BitmapIndexScan) && !tgv_same_pe((const Node *)a->qual, sa->scanrelid, (const Node *)b->qual, sb->scanrelid, pmap))
			return false;
		if (IsA(a, BitmapHeapScan))
			return tgv_same_pe((const Node *)((const BitmapHeapScan *)a)->bitmapqualorig, sa->scanrelid, (const Node *)((const BitmapHeapScan *)b)->bitmapqualorig, sb->scanrelid, pmap) &&
				   tgv_same_dim_plan_ex(es, a->lefttree, b->lefttree, pmap);
#define SAME_INDEX(T)                                                                                        \
	(((const T *)a)->indexid == ((const T *)b)->indexid &&                                                   \
	 tgv_same_pe((const Node *)((const T *)a)->indexqual, sa->scanrelid,                                     \
				 (const Node *)((const T *)b)->indexqual, sb->scanrelid, pmap))
		if (IsA(a, IndexScan))
			return SAME_INDEX(IndexScan);
		if (IsA(a, IndexOnlyScan))
			return SAME_INDEX(IndexOnlyScan);
		if (IsA(a, BitmapIndexScan))
			return SAME_INDEX(BitmapIndexScan);
#undef SAME_INDEX
		return true;
	}
	if (IsA(a, SubqueryScan))
		return tgv_same_pe((const Node *)a->qual, ((const Scan *)a)->scanrelid, (const Node *)b->qual, ((const Scan *)b)->scanrelid, pmap) &&
			   tgv_same_dim_plan_ex(es, ((const SubqueryScan *)a)->subplan, ((const SubqueryScan *)b)->subplan, pmap);
	if (IsA(a, ValuesScan))
		return tgv_same_pe((const Node *)((const ValuesScan *)a)->values_lists, ((const Scan *)a)->scanrelid, (const Node *)((const ValuesScan *)b)->values_lists, ((const Scan *)b)->scanrelid, pmap) &&
			   tgv_same_pe((const Node *)a->qual, ((const Scan *)a)->scanrelid, (const Node *)b->qual,
						   ((const Scan *)b)->scanrelid, pmap);
	if (IsA(a, FunctionScan)) {
		const FunctionScan *fa = (const FunctionScan *)a, *fb = (const FunctionScan *)b;
		return fa->funcordinality == fb->funcordinality &&
			   tgv_same_pe((const Node *)fa->functions, fa->scan.scanrelid, (const Node *)fb->functions,
						   fb->scan.scanrelid, pmap) &&
			   tgv_same_pe((const Node *)a->qual, fa->scan.scanrelid, (const Node *)b->qual, fb->scan.scanrelid, pmap);
	}
	if (IsA(a, Result))
		return !a->qual && !b->qual &&
			   tgv_same_pe(((const Result *)a)->resconstantqual, 0, ((const Result *)b)->resconstantqual, 0, pmap) &&
			   tgv_same_dim_plan_ex(es, a->lefttree, b->lefttree, pmap);
	if (IsA(a, Agg) || IsA(a, Sort) || IsA(a, Unique) || IsA(a, Material) || IsA(a, Limit) || IsA(a, Hash))
		return !a->qual && !b->qual && tgv_same_dim_plan_ex(es, a->lefttree, b->lefttree, pmap);
	if (IsA(a, NestLoop)) {
		const NestLoop *na = (const NestLoop *)a, *nb = (const NestLoop *)b;
		TgvParamMap rmap = pmap ? *pmap : (TgvParamMap){0};
		if (a->qual || b->qual || na->join.jointype != nb->join.jointype ||
			!tgv_same_pe((const Node *)na->join.joinqual, 0, (const Node *)nb->join.joinqual, 0, pmap) ||
			list_length(na->nestParams) != list_length(nb->nestParams) ||
			!tgv_same_dim_plan_ex(es, a->lefttree, b->lefttree, pmap))
			return false;
		for (int i = 0; i < list_length(na->nestParams); i++) {
			const NestLoopParam *pa = list_nth_node(NestLoopParam, na->nestParams, i);
			const NestLoopParam *pb = list_nth_node(NestLoopParam, nb->nestParams, i);
			if (!equal(pa->paramval, pb->paramval) || rmap.n >= 16)
				return false;
			rmap.from[rmap.n] = pa->paramno;
			rmap.to[rmap.n++] = pb->paramno;
		}
		return tgv_same_dim_plan_ex(es, a->righttree, b->righttree, rmap.n > 0 ? &rmap : NULL);
	}
	if (IsA(a, HashJoin) || IsA(a, MergeJoin))
		return !a->qual && !b->qual && tgv_same_dim_plan_ex(es, a->lefttree, b->lefttree, pmap) &&
			   tgv_same_dim_plan_ex(es, a->righttree, b->righttree, pmap);
	if (IsA(a, Append)) {
		const Append *aa = (const Append *)a, *ab = (const Append *)b;
		if (a->qual || b->qual || list_length(aa->appendplans) != list_length(ab->appendplans))
			return false;
		for (int i = 0; i < list_length(aa->appendplans); i++)
			if (!tgv_same_dim_plan_ex(es, list_nth(aa->appendplans, i), list_nth(ab->appendplans, i), pmap))
				return false;
		return true;
	}
	return false;
}
static bool tgv_same_dim_plan(EState *es, const Plan *a, const Plan *b)
{
	return tgv_same_dim_plan_ex(es, a, b, NULL);
}
static Node * tgv_remap_elem_m(Node *n, TgvPairElemMap *m) {
	if (!n)
		return NULL;
	if (IsA(n, Var)) {
		Var *v = (Var *)copyObject(n);
		if (v->varno == INDEX_VAR && v->varattno >= SIFT_AGG_ELEM_VATT && v->varattno < SIFT_AGG_ELEM_VATT + SIFT_AGG_XELEM_COLS) {
			const int c = v->varattno - SIFT_AGG_ELEM_VATT;
			if (c < 0 || c >= m->ncols || m->map[c] < 0)
				return (m->ok = false), (Node *)v;
			v->varattno = (AttrNumber)(SIFT_AGG_ELEM_VATT + m->map[c]);
		}
		return (Node *)v;
	}
	return expression_tree_mutator(n, tgv_remap_elem_m, m);
}
static bool tgv_pair_key_eq(const SiftAggSpec *s0, const SiftAggSpec *s1, const SiftTwoExtPlan *p0, const SiftTwoExtPlan *p1, const SiftTwoKeyPlan *k0, const SiftTwoKeyPlan *k1, const TgvPairElemMap *m) {
	return k0->kind != k1->kind			? false
		   : k0->kind == STWO_KEY_CONST ? equal(p0->consts[k0->idx], p1->consts[k1->idx])
		   : k0->kind == STWO_KEY_ELEM	? (k0->idx >= 0 && k0->idx < m->ncols && m->map[k0->idx] == k1->idx)
		   : k0->kind == STWO_KEY_ATTR
			   ? (k0->idx >= 0 && k0->idx < s0->nkeys && k1->idx >= 0 && k1->idx < s1->nkeys &&
				  s0->key[k0->idx].src == s1->key[k1->idx].src &&
				  s0->key[k0->idx].attno == s1->key[k1->idx].attno)
		   : k0->kind == STWO_KEY_JEXPR
			   ? (k0->idx < list_length(s0->ext->jexpr) && k1->idx < list_length(s1->ext->jexpr) &&
				  equal(list_nth(s0->ext->jexpr, k0->idx), list_nth(s1->ext->jexpr, k1->idx)))
			   : (k0->idx == k1->idx && k0->dim == k1->dim && k0->pay == k1->pay);
}
static bool tgv_two_recheck(ScanState *ss pg_attribute_unused(), TupleTableSlot *slot pg_attribute_unused()) { return true; }
SiftStatus sift_two_pg_project(bool *flag0, SiftAggGroup *arg0, CustomScanState *arg1, SubqueryScanState *arg2, void **arg3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		CustomScanState *css = (CustomScanState *)arg1;
		SubqueryScanState *sub = (SubqueryScanState *)arg2;
		TupleTableSlot *is = css->ss.ss_ScanTupleSlot;
		ExecClearTuple(is);
		(*flag0) = sift_agg_group_next((SiftAggGroup *)arg0, is->tts_values, is->tts_isnull);
		if ((*flag0)) {
			TupleTableSlot *mid = ExecStoreVirtualTuple(is);
			if (css->ss.ps.ps_ProjInfo) {
				ResetExprContext(css->ss.ps.ps_ExprContext);
				css->ss.ps.ps_ExprContext->ecxt_scantuple = mid;
				mid = ExecProject(css->ss.ps.ps_ProjInfo);
			}
			if (sub && sub->ss.ps.ps_ProjInfo) {
				ResetExprContext(sub->ss.ps.ps_ExprContext);
				sub->ss.ps.ps_ExprContext->ecxt_scantuple = mid;
				mid = ExecProject(sub->ss.ps.ps_ProjInfo);
			}
			(*arg3) = mid;
		}
	); }
SiftStatus sift_two_pg_fold(bool flag0, bool flag1, TwoState *arg0, SiftTwoExtPlan *arg1, void *arg2, void **arg3, void **arg4, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TwoState *st_p = (TwoState *)arg0;
		SiftTwoExtPlan *pl = (SiftTwoExtPlan *)arg1;
		SiftAggSpec *os = sift_two_fold_outer_spec(st_p->spec, pl, flag0, st_p->gcx);
		{
			pl->bail_no_cube = flag1;
			(*arg3) = os;
			(*arg4) = sift_two_fold_new(os, st_p->inputs, st_p->fold_cx, st_p->gcx, (TupleDesc)arg2);
		}
	); }
SiftStatus sift_two_pg_qual(bool *flag0, ExprState *arg0, ExprContext *arg1, TupleTableSlot *arg2, TupleTableSlot *arg3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ResetExprContext((ExprContext *)arg1);
		((ExprContext *)arg1)->ecxt_scantuple = (TupleTableSlot *)arg2;
		((ExprContext *)arg1)->ecxt_outertuple = (TupleTableSlot *)arg3;
		(*flag0) = ExecQual((ExprState *)arg0, (ExprContext *)arg1);
	); }
SiftStatus sift_two_pg_null_slot(PlanState *arg0, void **arg1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(*arg1) = ExecStoreAllNullTuple(
			MakeSingleTupleTableSlot(ExecGetResultType((PlanState *)arg0), &TTSOpsVirtual));
	); }
SiftStatus sift_two_pg_next(bool *flag0, PlanState *arg0, void **arg1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(*arg1) = ExecProcNode((PlanState *)arg0);
		(*flag0) = !TupIsNull((TupleTableSlot *)(*arg1));
	); }
SiftStatus sift_two_pg_spill(TwoHash *arg0, PlanState *arg1, void *arg2, void *arg3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_two_hash_join_spilled((TwoHash *)arg0, arg1 ? ExecGetResultType((PlanState *)arg1) : NULL,
								   (SiftTwoPairFn)arg2, arg3);
	); }
SiftStatus sift_two_pg_probe(ExprContext *arg0, TupleTableSlot *arg1, TwoHash *arg2, TupleTableSlot *arg3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		((ExprContext *)arg0)->ecxt_outertuple = ((ExprContext *)arg0)->ecxt_innertuple =
			(TupleTableSlot *)arg1;
		sift_two_hash_probe((TwoHash *)arg2, (TupleTableSlot *)arg3);
	); }
SiftStatus sift_two_pg_pair_source(bool *flag0, bool *flag1, int64 *index1, int64 *index2, int64 *index3, int64 *index4,
						int64 *index5, const SiftAggState *arg0, const SiftAggState *arg1, void **arg2,
						void **arg3, void **arg4, void **arg5, uint64 *value0, uint64 *value1, uint64 *value2,
						uint64 *value3, uint64 *value4, uint64 *value5)
{
	const SiftAggState *a = (const SiftAggState *)arg0, *b = (const SiftAggState *)arg1;
	const SiftAggScanSrc *sa = a->nsources == 1 ? &a->sources[0] : NULL,
						 *sb = b->nsources == 1 ? &b->sources[0] : NULL;
	(*flag0) = sa && sb;
	if ((*flag0)) {
		const SiftAggScopeRoute *ra = a->spec->route, *rb = b->spec->route;
		bool sk_eq = sa->nkeys == sb->nkeys;
		for (int i = 0; sk_eq && i < sa->nkeys; i++) {
			const ScanKeyData *ka = &sa->keys[i], *kb = &sb->keys[i];
			if (ka->sk_flags != kb->sk_flags || ka->sk_attno != kb->sk_attno || ka->sk_strategy != kb->sk_strategy || ka->sk_subtype != kb->sk_subtype || ka->sk_collation != kb->sk_collation || ka->sk_func.fn_oid != kb->sk_func.fn_oid)
				sk_eq = false;
			else if (!(ka->sk_flags & SK_ISNULL)) {
				if (ka->sk_flags & SK_SEARCHARRAY)
					sk_eq = datumIsEqual(ka->sk_argument, kb->sk_argument, false, -1);
				else if (OidIsValid(ka->sk_subtype)) {
					int16 tl;
					bool bv;
					{
						get_typlenbyval(ka->sk_subtype, &tl, &bv);
						sk_eq = datumIsEqual(ka->sk_argument, kb->sk_argument, bv, tl);
					}
				} else
					sk_eq = ka->sk_argument == kb->sk_argument;
			}
		} {
			(*index1) = a->nsources;
			(*index2) = b->nsources;
			(*index3) = sa->spec->ext ? sa->spec->ext->elem.group_leaf : -1;
			(*index4) = sb->spec->ext ? sb->spec->ext->elem.group_leaf : -1;
			(*index5) = (int64)(uintptr_t)a->css.ss.ps.state;
		} {
			(*value0) = (a->star ? 1 : 0) | (b->star ? 2 : 0) | (a->spec->marker ? 4 : 0) |
						(b->spec->marker ? 8 : 0) | (ra ? 16 : 0) | (rb ? 32 : 0) |
						(ra && !ra->keys ? 64 : 0) | (rb && !rb->keys ? 128 : 0) |
						(ra && rb && sift_agg_scope_route_same(ra, rb) ? 256 : 0) |
						(ra && ra->next ? 512 : 0) | (rb && rb->next ? 1024 : 0) |
						(ra && ra->once ? 2048 : 0) | (rb && rb->once ? 4096 : 0) |
						(sa->ops && sa->ops->jsonb && sa->ops->jsonb->unnest_two_level_multi ? 8192 : 0) |
						(sa->router ? 16384 : 0) | (sb->router ? 32768 : 0) | (sa->spec->ext ? 65536 : 0) |
						(sb->spec->ext ? 131072 : 0);
			(*value1) = (uint64)(ra ? (uint32)ra->summary_oid : 0) |
						((uint64)(rb ? (uint32)rb->summary_oid : 0) << 32);
			(*value2) = (uint64)(ra ? ra->ord : 0) | ((uint64)(rb ? rb->ord : 0) << 32);
			(*value3) = (uint64)(sa->index ? (uint32)RelationGetRelid(sa->index) : 0) |
						((uint64)(sb->index ? (uint32)RelationGetRelid(sb->index) : 0) << 32);
		} {
			(*value4) = (uint64)(uint32)RelationGetRelid(sa->heap) |
						((uint64)(uint32)RelationGetRelid(sb->heap) << 32);
			(*value5) = (uint64)(sa->spec->ext ? (uint32)sa->spec->ext->elem.fn : 0) |
						((uint64)(sb->spec->ext ? (uint32)sb->spec->ext->elem.fn : 0) << 32);
		} {
			(*arg2) = a->spec->ext;
			(*arg3) = b->spec->ext;
			(*arg4) = ((const CustomScan *)a->css.ss.ps.plan)->custom_plans;
			(*arg5) = ((const CustomScan *)b->css.ss.ps.plan)->custom_plans;
		}
		(*flag1) = sk_eq && equal(sa->spec->fact_quals, sb->spec->fact_quals) &&
				   equal(sa->spec->ext->where, sb->spec->ext->where) &&
				   equal(sa->spec->vqual, sb->spec->vqual);
	}
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_rewrite(bool *flag0, int64 *index1, int64 *index2, const SiftAggState *arg0,
					const SiftAggState *arg1, const SiftTwoExtPlan *arg2, const SiftTwoExtPlan *arg3,
					uint64 *arg4, uint64 *arg5, uint64 *value0, uint64 *value1, uint64 *value2)
{
	const SiftTwoExtPlan *p0 = (const SiftTwoExtPlan *)arg2, *p1 = (const SiftTwoExtPlan *)arg3;
	uint64 *m0 = arg4, *m1 = arg5;
	(*flag0) = p0->base.rewrite_dist_id && p0->base.rewrite_dist_id == p1->base.rewrite_dist_id;
	if ((*flag0)) {
		const SiftAggExt *x0 = ((const SiftAggState *)arg0)->sources[0].spec->ext,
						 *x1 = ((const SiftAggState *)arg1)->sources[0].spec->ext;
		{
			(*value0) = p0->base.rewrite_dist_id;
			(*value1) = SIFT_U64_PTR(x0->elem.col_leaf);
			(*value2) = SIFT_U64_PTR(x1->elem.col_leaf);
			(*index1) = x0->elem.ncols;
			(*index2) = x1->elem.ncols;
		} {
			SIFT_OUT4(m0, p0->mapped_elem_where_cols, p0->elem_where_cols, p0->elem_notnull_cols,
					  p0->mapped_notnull_elem_mask);
			m0[4] = p0->mapped_null_elem_mask;
		} {
			SIFT_OUT4(m1, p1->mapped_elem_where_cols, p1->elem_where_cols, p1->elem_notnull_cols,
					  p1->mapped_notnull_elem_mask);
			m1[4] = p1->mapped_null_elem_mask;
		}
	}
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_compatible(bool flag0, bool *flag1, int64 index1, int64 index2, void **arg0,
					   const SiftAggState *arg1, const SiftAggState *arg2, const SiftTwoExtPlan *arg3,
					   const SiftTwoExtPlan *arg4, void *arg5, uint64 value0, uint64 value1, uint64 *value2,
					   uint64 *value3, uint64 *value4, uint64 *value5, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		static int meta_buf[13];
		const SiftAggSpec *os = (const SiftAggSpec *)(*arg0),
						  *s0 = ((const SiftAggState *)arg1)->sources[0].spec,
						  *s1 = ((const SiftAggState *)arg2)->sources[0].spec;
		const SiftTwoExtPlan *p0 = (const SiftTwoExtPlan *)arg3, *p1 = (const SiftTwoExtPlan *)arg4;
		TgvPairElemMap m = {.ncols = (int)index1};
		bool ok;
		int nsub = 0;
		memcpy(m.map, arg5, sizeof(m.map));
		ok =
			(!s0->ext->elem_where && !s1->ext->elem_where) ||
			(flag0 ? equal(s0->ext->elem_where, s1->ext->elem_where)
				   : ((m.ok = true),
					  equal(tgv_remap_elem_m((Node *)s0->ext->elem_where, &m), s1->ext->elem_where) && m.ok));
		ok = ok && ((!p0->mapped_elem_quals && !p1->mapped_elem_quals) ||
					(flag0 ? equal(p0->mapped_elem_quals, p1->mapped_elem_quals)
						   : ((m.ok = true), equal(tgv_remap_elem_m((Node *)p0->mapped_elem_quals, &m),
												   p1->mapped_elem_quals) &&
												 m.ok)));
		for (int k = 0; ok && k < os->nkeys; k++)
			if (p0->keys[k].kind == STWO_KEY_ELEM && p0->keys[k].idx == (int)index2 && p1->keys[k].kind == STWO_KEY_CONST && p1->consts[p1->keys[k].idx]->constisnull)
				nsub++;
			else if (!tgv_pair_key_eq(s0, s1, p0, p1, &p0->keys[k], &p1->keys[k], &m))
				ok = false;
		ok = ok && nsub == 1;
		for (int k = 0; ok && k < p0->n_spine_keys; k++)
			ok = tgv_pair_key_eq(s0, s1, p0, p1, &p0->spine_keys[k], &p1->spine_keys[k], &m);
		(*flag1) = ok;
		if (ok) {
			int tmp[13] = {p0->mapped_raw_leaf,
						   p1->mapped_raw_leaf,
						   p0->dead_left_dim,
						   p1->dead_left_dim,
						   p0->mapping_entity_dim,
						   p1->mapping_entity_dim,
						   p0->n_spine_keys,
						   p1->n_spine_keys,
						   p0->month_date_rcol,
						   p1->month_date_rcol,
						   p0->month_iv_pay,
						   p1->month_iv_pay,
						   (int)lengthof(p0->lookup_group_pay)};
			{
				memcpy(meta_buf, tmp, sizeof(tmp));
				memcpy((void *)(uintptr_t)value0, p0->lookup_group_pay, sizeof(p0->lookup_group_pay));
				memcpy((void *)(uintptr_t)value1, p1->lookup_group_pay, sizeof(p1->lookup_group_pay));
				(*arg0) = meta_buf;
			} {
				(*value2) = (uint64)p0->lookup_dims | ((uint64)p1->lookup_dims << 32);
				(*value3) = p0->elem_where_cols | p0->mapped_elem_where_cols | p0->mapped_null_elem_mask |
							p0->mapped_notnull_elem_mask;
				(*value4) = (p0->has_month ? 1 : 0) | (p1->has_month ? 2 : 0) | (p0->month_shifted ? 4 : 0) |
							(p1->month_shifted ? 8 : 0);
				(*value5) = (uint64)(uint32)p0->month_unit | ((uint64)(uint32)p1->month_unit << 32);
			}
		}
	); }
SiftStatus sift_two_pg_bind(bool *flag0, int64 index1, int64 index2, TwoState *arg0, EState *arg1, SubqueryScanState *arg2, CustomScanState *arg3, List *arg4, List *arg5, uint64 value0, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		TwoState *st_p = (TwoState *)arg0;
		SubqueryScanState *sub = (SubqueryScanState *)arg2;
		CustomScanState *css = (CustomScanState *)arg3;
		SiftAggState *ist = (SiftAggState *)css;
		SiftTwoExtPlan *pl = (SiftTwoExtPlan *)(uintptr_t)value0;
		bool ok = true;
		for (int k = 0; ok && k < ist->nsources; k++)
			ok = ist->sources[k].ops && ist->sources[k].ops->jsonb &&
				 ist->sources[k].ops->jsonb->unnest_two_level &&
				 ist->sources[k].ops->jsonb->two_lookup_distinct_ok &&
				 ist->sources[k].ops->jsonb->two_gran_set_new;
		ok = ok &&
			 sift_agg_two_ext_plan_f2(st_p->spec, st_p->inputs, ist->spec,
									  sub ? sub->ss.ps.plan->targetlist : NIL, css->ss.ps.plan->targetlist,
									  (int)index2, sift_two_unused_left_dim(ist->spec->ext, css->custom_ps),
									  true, true, (List *)arg4, (List *)arg5, pl);
		if (ok) {
			pl->dead_lookup.dim_states = css->custom_ps;
			if (pl->mapped_raw_leaf >= 0)
				sift_two_bind_dead_lookup_plan(
					&ist->spec->ext->dim[pl->dead_left_dim], list_nth(css->custom_ps, pl->dead_left_dim),
					ist->nsources == 1 ? &ist->sources[0] : NULL, &pl->dead_lookup, st_p->gcx);
			if (pl->njexpr > 0 && !st_p->jexpr_cache[(int)index1])
				st_p->jexpr_cache[(int)index1] = MemoryContextAllocZero(
					((EState *)arg1)->es_query_cxt, pl->njexpr * sizeof(*st_p->jexpr_cache[(int)index1]));
			pl->jexpr_cache = st_p->jexpr_cache[(int)index1];
		}
		(*flag0) = ok;
	); }
SiftStatus sift_two_pg_key(bool *flag0, bool *flag1, int64 index1, int64 index2, int64 index3, int64 *index4, int64 *index5, const SiftTwoExtPlan *arg0, uint64 *value0, uint64 *value1) { {
		(*value0) = ((const SiftTwoExtPlan *)arg0)[(int)index1].keys[(int)index3].kind;
		(*value1) = ((const SiftTwoExtPlan *)arg0)[(int)index2].keys[(int)index3].kind;
		(*index4) = ((const SiftTwoExtPlan *)arg0)[(int)index1].keys[(int)index3].idx;
		(*index5) = ((const SiftTwoExtPlan *)arg0)[(int)index2].keys[(int)index3].idx;
		(*flag0) = ((const SiftTwoExtPlan *)arg0)[(int)index1].keys[(int)index3].kind == STWO_KEY_CONST &&
				   ((const SiftTwoExtPlan *)arg0)[(int)index1]
					   .consts[((const SiftTwoExtPlan *)arg0)[(int)index1].keys[(int)index3].idx]
					   ->constisnull;
		(*flag1) = ((const SiftTwoExtPlan *)arg0)[(int)index2].keys[(int)index3].kind == STWO_KEY_CONST &&
				   ((const SiftTwoExtPlan *)arg0)[(int)index2]
					   .consts[((const SiftTwoExtPlan *)arg0)[(int)index2].keys[(int)index3].idx]
					   ->constisnull;
	}
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_same_dim(bool *flag0, int64 index1, int64 index2, EState *arg0, const List *arg1, const List *arg2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(*flag0) = tgv_same_dim_plan((EState *)arg0, list_nth((const List *)arg1, (int)index1),
									 list_nth((const List *)arg2, (int)index2));
	); }
SiftStatus sift_two_pg_single(bool *flag0, CustomScanState *arg0, SiftAggState *arg1) {
	(*flag0) = ((SiftAggState *)arg1)->nsources == 1 &&
			   ((SiftAggState *)arg1)->sources[0].ops->jsonb->unnest_two_level_multi;
	if (((*flag0) && ((SiftAggState *)arg1)->sources[0].nrt > 0)) {
		ExecIndexEvalRuntimeKeys(((CustomScanState *)arg0)->ss.ps.ps_ExprContext,
								 ((SiftAggState *)arg1)->sources[0].rtkeys,
								 ((SiftAggState *)arg1)->sources[0].nrt);
	}
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_aggregate(bool *flag0, bool *flag1, bool *flag2, int64 index1, int64 *index2, int64 *index3, const SiftTwoExtPlan *arg0, const SiftTwoExtPlan *arg1, uint64 *value0, uint64 *value1) { {
		(*value0) = ((const SiftTwoExtPlan *)arg0)->base.agg[(int)index1].src;
		(*value1) = ((const SiftTwoExtPlan *)arg1)->base.agg[(int)index1].src;
		(*flag0) = ((const SiftTwoExtPlan *)arg0)->base.agg[(int)index1].has_bin;
		(*flag1) = ((const SiftTwoExtPlan *)arg1)->base.agg[(int)index1].has_bin;
		(*flag2) = memcmp(&((const SiftTwoExtPlan *)arg0)->base.agg[(int)index1].bin,
						  &((const SiftTwoExtPlan *)arg1)->base.agg[(int)index1].bin,
						  sizeof(((const SiftTwoExtPlan *)arg0)->base.agg[(int)index1].bin)) == 0;
		(*index2) = ((const SiftTwoExtPlan *)arg0)->base.agg[(int)index1].ecol;
		(*index3) = ((const SiftTwoExtPlan *)arg1)->base.agg[(int)index1].ecol;
	}
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_size(uint64 *value0) {
	(*value0) = sizeof(SiftTwoExtPlan);
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_dist_id(const SiftTwoExtPlan *arg0, uint64 *value0) {
	(*value0) = ((const SiftTwoExtPlan *)arg0)->base.rewrite_dist_id;
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_disjoint(bool flag0, int64 index1, SiftAggState *arg0, SiftTwoExtPlan *arg1, SiftTwoExtPlan *arg2, void *arg3) {
	((SiftTwoExtPlan *)arg1)->pair_disjoint_ecol = (int)index1;
	((SiftTwoExtPlan *)arg1)->pair_rollup_ok = flag0;
	((SiftTwoExtPlan *)arg1)->pair_ok_grans = ((SiftTwoExtPlan *)arg2)->pair_check_grans =
		((SiftAggState *)arg0)->sources[0].ops->jsonb->two_gran_set_new((MemoryContext)arg3);
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_bail(bool flag0, bool *flag1, int64 index1, const TwoState *arg0, SiftAggState *arg1, SiftTwoExtPlan *arg2, bool *arg3, TwoHash *arg4, SiftErrBuf *err) { SIFT_LEAF_TRY(
		((SiftTwoExtPlan *)arg2)->data_bailed = (bool *)arg3;
		(*flag1) = flag0 && sift_two_arm_star_open((SiftAggState *)arg1, (SiftTwoExtPlan *)arg2);
		if ((*flag1)) {
			sift_two_bind_plan_hash((const TwoState *)arg0, (int)index1, (TwoHash *)arg4,
									(SiftTwoExtPlan *)arg2);
		}
	); }
SiftStatus sift_two_pg_bind_star(bool flag0, SiftTwoExtPlan *arg0) {
	((SiftTwoExtPlan *)arg0)->bail_no_cube = flag0;
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_agg_info(bool *flag0, bool *flag1, bool *flag2, int64 *index1, const Aggref *arg0, uint64 *value0, uint64 *value1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const Aggref *a = (const Aggref *)arg0;
		Aggref pl = *a;
		SiftAggKind k = 0;
		{
			pl.aggfilter = NULL;
			(*index1) = list_length(a->args);
		} {
			(*flag0) = a->agglevelsup == 0;
			(*flag1) = a->agglevelsup == 0 && sift_agg_agg_kind(&pl, &k);
			(*flag2) = (*index1) == 1 && IsA(linitial_node(TargetEntry, a->args)->expr, RowExpr);
			(*value0) = a->aggtype;
			(*value1) = k;
		}
	); }
SiftStatus sift_two_pg_agg_arg(const Aggref *arg0, void **arg1, uint64 *value0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const Aggref *a = (const Aggref *)arg0;
		SiftAggKind k = (SiftAggKind)(*value0);
		Expr *arg = k == SAGG_COUNT_STAR ? (Expr *)makeBoolConst(true, false)
										 : linitial_node(TargetEntry, a->args)->expr;
		{
			(*arg1) = !a->aggfilter ? (Node *)(k == SAGG_COUNT_STAR ? NULL : arg)
									: sift_agg_case_when((Node *)a->aggfilter, (Node *)arg);
			(*value0) = (a->aggfilter && k == SAGG_COUNT_STAR) ? SAGG_COUNT : k;
		}
	); }
SiftStatus sift_two_pg_genref(bool *flag0, TwoPlan *arg0, Aggref *arg1, SiftAggCall *arg2, Expr *arg3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TwoPlan *t = (TwoPlan *)arg0;
		Aggref *a = (Aggref *)arg1;
		SiftAggCall *g = (SiftAggCall *)arg2;
		Expr *arg = (Expr *)arg3;
		(*flag0) = a->aggsplit == AGGSPLIT_SIMPLE && (!a->aggdistinct || list_length(a->aggdistinct) == 1);
		if ((*flag0)) {
			Aggref *ref = copyObject(a);
			{
				g->kind = SAGG_GEN_PG;
				ref->aggfilter = NULL;
				linitial_node(TargetEntry, ref->args)->expr =
					(Expr *)makeVar(1, g->arg.attno, exprType((Node *)arg), exprTypmod((Node *)arg),
									exprCollation((Node *)arg), 0);
			} {
				t->spec->genref = lappend(t->spec->genref, ref);
				record_plan_function_dependency(t->root, a->aggfnoid);
				t->spec->agg[t->spec->naggs++] = *g;
			}
		}
	); }
SiftStatus sift_two_pg_builtin(bool *flag0, bool *flag1, bool *flag2, bool *flag3, bool *flag4, const Aggref *arg0, void **arg1, SiftErrBuf *err) { SIFT_LEAF_TRY( {
			(*flag0) = get_func_namespace(((const Aggref *)arg0)->aggfnoid) == PG_CATALOG_NAMESPACE;
			(*flag1) = ((const Aggref *)arg0)->aggorder != NIL;
			(*flag2) = ((const Aggref *)arg0)->aggkind == AGGKIND_NORMAL;
			(*flag3) = ((const Aggref *)arg0)->aggvariadic;
			(*flag4) = ((const Aggref *)arg0)->aggdistinct != NIL;
			(*arg1) = get_func_name(((const Aggref *)arg0)->aggfnoid);
		}
	); }
SiftStatus sift_two_pg_begin(int64 index1, TwoState *arg0, EState *arg1, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		TwoState *st_p = (TwoState *)arg0;
		EState *es = (EState *)arg1;
		const CustomScan *cs = (const CustomScan *)st_p->css.ss.ps.plan;
		List *dp = (List *)list_nth(cs->custom_private, 4);
		int narms;
		{
			st_p->spec = sift_agg_spec_unpack(linitial(cs->custom_private), es->es_param_list_info);
			st_p->inputs = copyObject(lsecond(cs->custom_private));
			st_p->labels = lthird(cs->custom_private);
			st_p->sort = lfourth(cs->custom_private);
			st_p->dims = dp ? copyObject(linitial(dp)) : NIL;
			st_p->ndims = list_length(st_p->dims);
			st_p->id_attno =
				list_length(cs->custom_private) >= 6 ? intVal(list_nth(cs->custom_private, 5)) : 0;
			st_p->arm_id_attnos =
				list_length(cs->custom_private) >= 8 ? (List *)list_nth(cs->custom_private, 7) : NIL;
		}
		foreach_int(a, (List *)list_nth(cs->custom_private, 6)) st_p->disjoint_arms =
			bms_add_member(st_p->disjoint_arms, a);
		if (list_length(cs->custom_private) >= 9)
			foreach_int(a, (List *)list_nth(cs->custom_private, 8)) st_p->stored_arms =
				bms_add_member(st_p->stored_arms, a);
		fix_opfuncids((Node *)st_p->inputs);
		if (dp) {
			Node *post = copyObject(lsecond(dp));
			st_p->dim_kind = palloc_array(int, st_p->ndims);
			foreach_node (List, dm, st_p->dims) {
				fix_opfuncids(lsecond(dm));
				fix_opfuncids(lthird(dm));
				fix_opfuncids(lfourth((List *)lfourth(dm)));
				st_p->dim_kind[foreach_current_index(dm)] = intVal(linitial(dm));
			} {
				fix_opfuncids(post);
				st_p->post = ExecInitQual((List *)post, NULL);
				st_p->post_cx = CreateExprContext(es);
				st_p->hash_cx = CreateExprContext(es);
			}
		}
		st_p->fold_cx = CreateExprContext(es);
		if (st_p->sort)
			st_p->sorted_slot = ExecInitExtraTupleSlot(es, st_p->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor,
													   &TTSOpsMinimalTuple);
		{
			narms = list_length(cs->custom_plans) - st_p->ndims;
			st_p->jexpr_cache = palloc0_array(struct SiftAggPgExpr **, narms);
		}
		foreach_ptr (Plan, arm, cs->custom_plans)
			if (foreach_current_index(arm) >= narms)
				st_p->css.custom_ps = lappend(st_p->css.custom_ps, ExecInitNode(arm, es, (int)index1));
			else
				st_p->arms = lappend(st_p->arms, ExecInitNode(arm, es, (int)index1));
	); }
SiftStatus sift_two_pg_exec(TwoState *arg0, void **arg1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TwoState *st_p = (TwoState *)arg0;
		MemoryContext old = CurrentMemoryContext;
		{
			(*arg1) = ExecScan(&st_p->css.ss, sift_tgv_two_next, tgv_two_recheck);
			MemoryContextSwitchTo(old);
		}
	); }
SiftStatus sift_two_pg_slots(TwoState *arg0, void **arg1, void **arg2) {
	TwoState *st_p = (TwoState *)arg0;
	(*arg1) = st_p->css.custom_ps;
	(*arg2) = st_p->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor;
	return SIFT_STATUS_OK;
}
SiftStatus sift_two_pg_estate(TwoState *arg0, void **arg1) {
	TwoState *st_p = (TwoState *)arg0;
	(*arg1) = st_p->css.ss.ps.state;
	return SIFT_STATUS_OK;
}
#ifdef SIFT_TESTING
#include "core/span.h"
#endif
#include "access/visibilitymap.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_operator_d.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "storage/latch.h"
#include "storage/proc.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "utils/uuid.h"
#include "utils/varlena.h"
#include "agg/ffi.h"
#include "agg/par/ffi.h"
#include "agg/gen/gen.h"
#include "agg/expr/pg.h"
#include "agg/two/ffi.h"
#include "col/hll.h"
#include "core/ffi.h"
#include "postgres/callbacks/exec.h"
static inline void sift_fused_drain(SiftFusedDistinct *f, SiftFusedVisitFn fn, void *arg)
{
	SiftFusedIter it;
	uint32		gid;
	uint64		val;
	uint64		mask;
	sift_fused_iter_init(f, &it, true);
	while (sift_fused_iter_next(f, &it, &gid, &val, &mask))
		fn(arg, gid, val, mask);
	sift_fused_free(f);
}
static inline void sift_hbytes_init(SiftHugeBytes *b, MemoryContext cx) {
	memset(b, 0, sizeof(*b));
	b->cx = cx;
}
static inline void sift_hbytes_free(SiftHugeBytes *b) {
	if (b->buf != NULL)
		pfree(b->buf);
	memset(b, 0, sizeof(*b));
}
static inline void sift_hbytes_put(SiftHugeBytes *b, const void *p, Size n) {
	if (n > 0)
		memcpy(sift_hbytes_room(b, n), p, n);
	b->len += n;
}
static inline void sift_hbytes_align(SiftHugeBytes *b) {
	const Size	pad = MAXALIGN(b->len) - b->len;
	if (pad > 0)
		memset(sift_hbytes_room(b, pad), 0, pad);
	b->len += pad;
}
static inline void sift_hbytes_put1(SiftHugeBytes *b, uint8 c) {
	*sift_hbytes_room(b, 1) = c;
	b->len++;
}
SiftStatus sift_pg_put_datum_byref(int64 num0, void *ptr0, uint64 value0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Datum d = (Datum)value0;
		int16 tl = (int16)num0;
		struct varlena *fl = (tl == -1 && VARATT_IS_EXTERNAL(DatumGetPointer(d)))
								 ? pg_detoast_datum((struct varlena *)DatumGetPointer(d))
								 : NULL;
		const void *p = fl ? (const void *)fl : DatumGetPointer(d);
		const uint32 len = (uint32)datumGetSize(PointerGetDatum(p), false, tl);
		{
			sift_hbytes_put(ptr0, &len, sizeof(len));
			sift_hbytes_put(ptr0, p, len);
		}
		if (fl && (Pointer)fl != DatumGetPointer(d))
			pfree(fl);
	); }
SiftStatus sift_pg_rw_fifo(void *ptr0, void *ptr1, void *ptr2, void *ptr3, void *ptr4, void **ptr5, uint64 value0, uint64 *value1, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st) {
		if (value0 == 0) {
			SiftAggGroup *g = ptr0;
			SiftAggFifo *h = ptr2;
			const SiftAggSpec *sp = g->spec;
			TupleDesc d;
			{
				MemoryContextSwitchTo(ptr1);
				d = CreateTemplateTupleDesc(sp->nkeys + sp->naggs);
			}
			for (int i = 0; i < sp->nkeys; i++)
				TupleDescInitEntry(d, i + 1, NULL,
								   (g->gkeys && sift_agg_genkeys_is(g->gkeys, i))
									   ? sift_agg_genkeys_typid(g->gkeys, i)
									   : sp->key[i].typid,
								   -1, 0);
			for (int j = 0; j < sp->naggs; j++)
				TupleDescInitEntry(d, sp->nkeys + j + 1, NULL, sp->agg[j].restype, -1, 0);
			{
				sift_tupdesc_finalize(d);
				sift_agg_fifo_open(h, ptr1);
				(*ptr5) = MakeSingleTupleTableSlot(d, &TTSOpsMinimalTuple);
				MemoryContextSwitchTo(h->row_cx);
			}
			while (group_tables_next(g, ptr3, ptr4))
				sift_agg_fifo_put(h, d, ptr3, ptr4);
		} else {
			TupleTableSlot *sl = sift_agg_fifo_get(ptr0, ptr1);
			(*value1) = sl != NULL;
			if (sl) {
				const TupleDesc d = sl->tts_tupleDescriptor;
				slot_getallattrs(sl);
				for (int c = 0; c < d->natts; c++) {
					((bool *)ptr3)[c] = sl->tts_isnull[c];
					((Datum *)ptr2)[c] = sl->tts_isnull[c]
											 ? (Datum)0
											 : datumCopy(sl->tts_values[c], TupleDescAttr(d, c)->attbyval,
														 TupleDescAttr(d, c)->attlen);
				}
			}
		}
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}
SiftStatus sift_pg_vet_fetch(void *ptr0, uint64 value0, uint64 value1, uint64 *value2, uint64 *value3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggVet *v = ptr0;
		if (value0 == 3) {
			ItemPointerData ptr;
			bool ag = false, dd = false;
			{
				ItemPointerSet(&ptr, (BlockNumber)value1, (OffsetNumber)(*value2));
				(*value3) = table_index_fetch_tuple(v->fetch, &ptr, v->snap, v->slot, &ag, &dd);
			}
		} else if (((*value2) = sift_agg_vet_fetch(v, value1)))
			(*value3) = ((uint64)ItemPointerGetBlockNumberNoCheck(&v->slot->tts_tid) << 16) |
						ItemPointerGetOffsetNumberNoCheck(&v->slot->tts_tid);
	); }
SiftStatus sift_pg_gpu(int64 num0, uint64 value1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (value1 != 0)
			ResetLatch(MyLatch);
		(void)WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, (int)num0,
						PG_WAIT_EXTENSION);
		if (value1 == 0)
			ResetLatch(MyLatch);
		CHECK_FOR_INTERRUPTS();
	); }
SiftStatus sift_pg_win_cb(uint64 value1, uint64 value2, uint64 value3, uint64 value4, uint64 *value5, SiftErrBuf *err) { SIFT_LEAF_TRY(
		double va, vb, r;
		{
			memcpy(&va, &value3, sizeof(va));
			memcpy(&vb, &value4, sizeof(vb));
			r = sift_f8_add(sift_nan_op(value1 != 0, value2 != 0), va, vb);
			memcpy(&(*value5), &r, sizeof(r));
		}
	); }
SiftStatus sift_pg_dist_callback_sum(void *ptr0, void *ptr1, uint64 value1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		double d;
		{
			memcpy(&d, &value1, sizeof(d));
			group_sum_f64(ptr0, d, sift_agg_nan_op(ptr1));
		}
	); }
SiftStatus sift_pg_mem(void *ptr0, uint64 value0, uint64 value1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (value0 == 0)
			sift_mem_init_slice(&((SiftAggGroup *)ptr0)->mt, value1 != 0 ? "agg_group" : "agg_group_nospill",
								((SiftAggGroup *)ptr0)->cx, false, SIFT_BUDGET_HASH_MEM,
								((SiftAggGroup *)ptr0)->budget);
		else if (value1 != 0)
			sift_mem_assert_within(ptr0);
		else
			sift_mem_assert_sampled((SiftMemTracker *)ptr0);
	); }
SiftStatus sift_pg_mcxt_create(int64 num0, int64 *num1, void *ptr0, void **ptr1, void **ptr2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (num0 == 4) {
			(*ptr2) = sift_mem_allocset_create(ptr0, "sift agg top k");
			(*num1) = ((TupleDesc)(*ptr1))->natts;
		} else {
			(*ptr1) = num0 == 1 ? AllocSetContextCreate(ptr0, "sift window frame emit", ALLOCSET_SMALL_SIZES)
					  : num0 == 2
						  ? AllocSetContextCreate(ptr0, "sift window spill batch", ALLOCSET_SMALL_SIZES)
					  : num0 == 3 ? sift_mem_allocset_create(ptr0, "sift window partsort mem")
								  : sift_mem_allocset_create(ptr0, "sift window frame");
		}
	); }
SiftStatus sift_pg_exec_proc_node(void *ptr0, void **ptr1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		TupleTableSlot *ts;
		ts = ExecProcNode(ptr0);
		(*ptr1) = TupIsNull(ts) ? NULL : ts;
	); }
SiftStatus sift_pg_fused_create(void *ptr0, void **ptr1, uint64 value1, SiftErrBuf *err) { SIFT_LEAF_TRY((*ptr1) = sift_fused_create(ptr0, value1)); }
SiftStatus sift_pg_fused_add(void *ptr0, void *ptr1, void *ptr2, void *ptr3, uint64 value1, uint64 *value2, SiftErrBuf *err) { SIFT_LEAF_TRY((*value2) = sift_fused_add_batch(ptr0, ptr1, ptr2, ptr3, (uint32)value1)); }
SiftStatus sift_pg_fused_each(void *ptr0, void *ptr1, void *ptr2, uint64 value1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_fused_set_budget(ptr0, value1);
		sift_fused_each(ptr0, (SiftFusedVisitFn)ptr1, ptr2);
	); }
SiftStatus sift_pg_fused_drain(void *ptr0, void *ptr1, void *ptr2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_fused_drain(ptr0, (SiftFusedVisitFn)ptr1, ptr2)); }
SiftStatus sift_pg_hbytes_init(void *ptr0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_hbytes_init(ptr0, CurrentMemoryContext)); }
SiftStatus sift_pg_hbytes_init_context(void *ptr0, void *ptr1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_hbytes_init(ptr0, ptr1)); }
SiftStatus sift_pg_hbytes_free(void *ptr0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_hbytes_free(ptr0)); }
SiftStatus sift_pg_hbytes_put(void *ptr0, void *ptr1, uint64 value1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_hbytes_put(ptr0, ptr1, (size_t)value1)); }
SiftStatus sift_pg_hbytes_byte(void *ptr0, uint64 value1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_hbytes_put1(ptr0, (uint8)value1)); }
SiftStatus sift_pg_hbytes_zero(void *ptr0, uint64 value1, SiftErrBuf *err) { SIFT_LEAF_TRY(memset(sift_hbytes_room(ptr0, (size_t)value1), 0, (size_t)value1)); }
SiftStatus sift_pg_hbytes_align(void *ptr0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_hbytes_align(ptr0)); }
SiftStatus sift_pg_cells_enter(void *ptr0, void *ptr1, void **ptr2, void *ptr3, void **ptr4, uint64 value0, uint64 value1, SiftErrBuf *err) {
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st) {
		MemoryContextSwitchTo(((SiftAggGroup *)ptr0)->cx);
		if (value1 != 0) {
			if (value0 == UINT64_MAX) {
				group_filter_use(ptr0, ptr1, ptr3);
			} else {
				group_filter_use_mask(ptr0, ptr1, ptr3, value0);
			}
		} else {
			(void)0;
		}
		if ((((SiftAggGroup *)ptr0)->spec->nkeys > 0 && ((SiftAggGroup *)ptr0)->gkeys)) {
			(void)(*(SiftVec *const **)(*ptr2) = sift_agg_genkeys_apply(((SiftAggGroup *)ptr0)->gkeys, ptr1,
																		*(SiftVec *const **)(*ptr2), true));
		} else {
			(void)0;
		}
		(*ptr4) = saved_cx;
		saved_cx = ((SiftAggGroup *)ptr0)->cx;
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}
SiftStatus sift_pg_rw_init_slot(void *ptr0, void *ptr1, void **ptr2, uint64 value0, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st) {
		MemoryContextSwitchTo(ptr0);
		(*ptr2) = (void *)TYPEALIGN(SIFT_VEC_ALIGN, palloc0((Size)value0));
		sift_hbytes_init(ptr1, ptr0);
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}
SiftStatus sift_pg_rw_sort_begin(int64 num0, void *ptr0, void **ptr1, SiftErrBuf *err)
{
	SiftStatus st;
	MemoryContext volatile saved_cx = CurrentMemoryContext;
	SIFT_HOST_TRY(err, st) {
		MemoryContextSwitchTo(ptr0);
		(*ptr1) = tuplesort_begin_datum(BYTEAOID, ByteaLessOperator, InvalidOid, false, (int)num0, NULL,
										TUPLESORT_NONE);
	}
	SIFT_HOST_CATCH();
	MemoryContextSwitchTo(saved_cx);
	return st;
}
SiftStatus sift_pg_rw_sort_put(void *ptr0, void *ptr1, uint64 value1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SET_VARSIZE(ptr1, (uint32)value1);
		tuplesort_putdatum(ptr0, PointerGetDatum(ptr1), false);
	); }
SiftStatus sift_pg_rw_sort_get(void *ptr0, void **ptr1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Datum dm = 0;
		bool nl = false;
		(*ptr1) = tuplesort_getdatum(ptr0, true, false, &dm, &nl, NULL)
					  ? (void *)VARDATA_ANY(DatumGetByteaPP(dm))
					  : NULL;
	); }
SiftStatus sift_pg_vet(void *ptr0, uint64 value1, uint64 *value2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(*value2) =
			VM_ALL_VISIBLE(((SiftAggVet *)ptr0)->heap, (BlockNumber)value1, &((SiftAggVet *)ptr0)->vmbuf);
	); }
