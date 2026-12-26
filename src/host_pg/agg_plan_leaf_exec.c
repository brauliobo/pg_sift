/*
 * host_pg/agg_plan_leaf_exec.c - Flat `SIFT_HOST_TRY`-guarded PG Executor/Slot/
 * Fmgr/BufFile/Relation/Index/Star leaf primitives (`sift_s1_exec_leaf`) for
 * Slice 1 Rust-driven executor subsystems (`gen`, `star`). Zero C loops, zero C entrypoints.
 */
#include "postgres.h"
#include "utils/sortsupport.h"
#include "utils/typcache.h"

#include "access/table.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_proc.h"
#include "nodes/makefuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parse_agg.h"
#include "parser/parse_relation.h"
#include "parser/parsetree.h"
#include "pgstat.h"
#include "utils/acl.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/rls.h"

#include "agg/datum.h"
#include "agg/exec/int.h"
#include "agg/gen/sort.h"
#include "agg/group/nan.h"
#include "agg/order/bsort.h"
#include "agg/order/cut.h"
#include "agg/osa/mode.h"
#include "agg/osa/osa.h"
#include "agg/osa/ship.h"
#include "agg/pct.h"
#include "agg/pg_exec.h"
#include "agg/plan_id.h"
#include "agg/safety.h"
#include "agg/scope/route.h"
#include "agg/star/cost.h"
#include "agg/star/intersect.h"
#include "agg/star/lazy_int.h"
#include "agg/star/run_int.h"
#include "agg/vexpr/str.h"
#include "core/catname.h"
#include "core/int_key.h"
#include "host_pg/agg_plan_leaf.h"

static void s1_star_emit_nulls(void *ctx, int d, const SiftStarDim *b) { sift_agg_pipe_unmatched(ctx, d, b); }
__attribute__((weak)) void sift_s1_hyb_exec_leaf(uint32 op pg_attribute_unused(), S1Io *io pg_attribute_unused()) {}

static FunctionCallInfo
s1_gen_init_fn(Oid fn, Expr *e, FmgrInfo *fi, int nargs, Oid coll, AggState *as)
{
	FunctionCallInfo fc = palloc0(SizeForFunctionCallInfo(nargs));
	fmgr_info(fn, fi);
	if (e)
		fmgr_info_set_expr((Node *) e, fi);
	InitFunctionCallInfoData(*fc, fi, nargs, coll, (Node *) as, NULL);
	return fc;
}

static Datum
s1_gen_col_datum(const AggGenCol *col, const SiftVec *v, uint16 r, bool *isnull)
{
	if ((*isnull = !is_valid(v, r)))
		return (*isnull = !acc_nan_row(v, r)) ? (Datum) 0 : sift_col_nan_numeric();
	if (v->type == SVEC_F64)
		return col->typid == FLOAT4OID ? sift_f4_datum(((const double *) v->data)[r]) : Float8GetDatum(((const double *) v->data)[r]);
	if (v->type == SVEC_NUM128)
		return sift_agg_scaled_numeric(((const SiftI128 *) v->data)[r], col->scale);
	if (v->type == SVEC_STRVIEW)
		return PointerGetDatum(cstring_to_text_with_len((const char *) sift_strview_bytes(&((const SiftStrView *) v->data)[r]), ((const SiftStrView *) v->data)[r].len));
	if (v->type == SVEC_DICT32)
		return sift_agg_dict_text(v, r);
	if (v->type == SVEC_DATUM)
		return ((const Datum *) v->data)[r];
	{
		int64		x = v->type == SVEC_I32 ? ((const int32 *) v->data)[r] : v->type == SVEC_BOOL ? ((const uint8 *) v->data)[r] : ((const int64 *) v->data)[r];
		return col->typid == NUMERICOID ? sift_agg_scaled_numeric(sift_i128_of_i64(x), col->scale) : group_int_datum(col->typid, x);
	}
}

static Datum
s1_gen_invoke(AggGen *gen, AggGenAgg *ga, FunctionCallInfo fc, bool is_final, bool switch_tmp, bool *isnull)
{
	MemoryContext old = switch_tmp ? MemoryContextSwitchTo(gen->tmp->ecxt_per_tuple_memory) : CurrentMemoryContext;
	Datum		res;
	gen->as->curpertrans = is_final ? NULL : &ga->pertrans;
	gen->as->curperagg = is_final ? &ga->peragg : NULL;
	gen->as->curaggcontext = ga->cx;
	fc->isnull = false;
	res = FunctionCallInvoke(fc);
	*isnull = fc->isnull;
	if (switch_tmp)
		MemoryContextSwitchTo(old);
	return res;
}

static void
s1_gen_keep_state(AggGenAgg *ga, AggAcc *acc, int64 f, Datum ov, Datum nv, bool nvnull)
{
	if (!ga->tbyval && DatumGetPointer(nv) != DatumGetPointer(ov))
	{
		if (!nvnull)
		{
			MemoryContext old = MemoryContextSwitchTo(ga->cx->ecxt_per_tuple_memory);
			if (!(DatumIsReadWriteExpandedObject(nv, false, ga->tlen) && MemoryContextGetParent(DatumGetEOHP(nv)->eoh_context) == CurrentMemoryContext))
				nv = datumCopy(nv, ga->tbyval, ga->tlen);
			MemoryContextSwitchTo(old);
		}
		if (!(f & AGGGEN_NULL))
		{
			if (DatumIsReadWriteExpandedObject(ov, false, ga->tlen))
				DeleteExpandedObject(ov);
			else
				pfree(DatumGetPointer(ov));
		}
	}
	acc->v0 = (uint64) nv;
	acc->n = (f & ~(AGGGEN_NULL | AGGGEN_NOVAL)) | (nvnull ? AGGGEN_NULL : 0);
}

static uint64
s1_gen_leaf_op(S1Io *io)
{
	int64		sub = io->i[0];
	uint64		a0 = io->a[0], a1 = io->a[1], a2 = io->a[2], a3 = io->a[3], a4 = io->a[4], a5 = io->a[5];
	AggGen	   *gen = S1_P(AggGen *, a0);
	AggGenAgg  *ga = S1_P(AggGenAgg *, a1), *ga0 = S1_P(AggGenAgg *, a0);
	switch (sub)
	{
		case 2:
			{
				Aggref	   *ref = S1_P(Aggref *, a1);
				MemoryContext old = MemoryContextSwitchTo(gen->cx);
				AggGenAgg  *nga = palloc0(sizeof(AggGenAgg));
				HeapTuple	tup = SearchSysCache1(AGGFNOID, ObjectIdGetDatum(ref->aggfnoid));
				HeapTuple	proc = SearchSysCache1(PROCOID, ObjectIdGetDatum(ref->aggfnoid));
				Oid			inT[FUNC_MAX_ARGS], owner, infn, iop;
				int			nA = get_aggregate_argtypes(ref, inT), j = (int) a2;
				Form_pg_aggregate ag;
				AclResult	ar;
				Expr	   *e = NULL;
				Datum		txt;
				SIFT_INVARIANT(HeapTupleIsValid(tup) && HeapTupleIsValid(proc), "cache lookup failed for aggregate %u", ref->aggfnoid);
				ag = (Form_pg_aggregate) GETSTRUCT(tup);
				owner = ((Form_pg_proc) GETSTRUCT(proc))->proowner;
				if ((ar = object_aclcheck(ProcedureRelationId, ref->aggfnoid, GetUserId(), ACL_EXECUTE)) != ACLCHECK_OK)
					aclcheck_error(ar, OBJECT_AGGREGATE, sift_func_name(ref->aggfnoid));
				if (OidIsValid(ag->aggtransfn) && (ar = object_aclcheck(ProcedureRelationId, ag->aggtransfn, owner, ACL_EXECUTE)) != ACLCHECK_OK)
					aclcheck_error(ar, OBJECT_FUNCTION, sift_func_name(ag->aggtransfn));
				if (OidIsValid(ag->aggfinalfn) && (ar = object_aclcheck(ProcedureRelationId, ag->aggfinalfn, owner, ACL_EXECUTE)) != ACLCHECK_OK)
					aclcheck_error(ar, OBJECT_FUNCTION, sift_func_name(ag->aggfinalfn));
				nga->j = j;
				nga->spec = &gen->spec->agg[j];
				nga->ref = ref;
				nga->nargs = list_length(ref->args);
				nga->ntrans = (int) a3;
				nga->arg = palloc0(Max(nga->nargs, 1) * sizeof(AggGenArg));
				nga->ordered = ref->aggkind != AGGKIND_NORMAL;
				nga->hyp = ref->aggkind == AGGKIND_HYPOTHETICAL;
				nga->distinct = ref->aggdistinct != NIL;
				nga->sorted = nga->ordered || nga->distinct || ref->aggorder != NIL;
				nga->transtype = resolve_aggregate_transtype(ref->aggfnoid, ag->aggtranstype, inT, nA);
				get_typlenbyval(nga->transtype, &nga->tlen, &nga->tbyval);
				get_typlenbyval(ref->aggtype, &nga->rlen, &nga->rbyval);
				build_aggregate_transfn_expr(inT, nA, list_length(ref->aggdirectargs), ref->aggvariadic, nga->transtype, ref->inputcollid, ag->aggtransfn, InvalidOid, &e, NULL);
				nga->tfc = s1_gen_init_fn(ag->aggtransfn, e, &nga->transfn, 1 + nga->ntrans, ref->inputcollid, gen->as);
				nga->strict = nga->transfn.fn_strict;
				nga->ndirect = list_length(ref->aggdirectargs);
				if (OidIsValid(ag->aggfinalfn))
				{
					nga->has_final = true;
					nga->nfinal = ag->aggfinalextra ? nA + 1 : nga->ndirect + 1;
					build_aggregate_finalfn_expr(inT, nga->nfinal, nga->transtype, ref->aggtype, ref->inputcollid, ag->aggfinalfn, &e);
					nga->ffc = s1_gen_init_fn(ag->aggfinalfn, e, &nga->finalfn, nga->nfinal, ref->inputcollid, gen->as);
				}
				if (OidIsValid(ag->aggcombinefn))
				{
					nga->has_combine = true;
					nga->cfc = s1_gen_init_fn(ag->aggcombinefn, NULL, &nga->combinefn, 2, ref->inputcollid, gen->as);
				}
				if (OidIsValid(ag->aggserialfn))
				{
					build_aggregate_serialfn_expr(ag->aggserialfn, &e);
					nga->sfc = s1_gen_init_fn(ag->aggserialfn, e, &nga->serialfn, 1, InvalidOid, gen->as);
					build_aggregate_deserialfn_expr(ag->aggdeserialfn, &e);
					nga->dfc = s1_gen_init_fn(ag->aggdeserialfn, e, &nga->deserialfn, 2, InvalidOid, gen->as);
				}
				txt = SysCacheGetAttr(AGGFNOID, tup, Anum_pg_aggregate_agginitval, &nga->initnull);
				if (!nga->initnull)
				{
					getTypeInputInfo(nga->transtype, &infn, &iop);
					nga->initval = OidInputFunctionCall(infn, TextDatumGetCString(txt), iop, -1);
				}
				ReleaseSysCache(proc);
				ReleaseSysCache(tup);
				nga->dir = palloc0(Max(nga->ndirect, 1) * sizeof(Datum));
				nga->dirnull = palloc0(Max(nga->ndirect, 1) * sizeof(bool));
				nga->cx = CreateStandaloneExprContext();
				nga->pertrans.aggref = ref;
				nga->peragg.aggref = ref;
				gen->agg[j] = nga;
				gen->sorted |= nga->sorted;
				MemoryContextSwitchTo(old);
				return S1_U(nga);
			}
		case 5:
			{
				const Aggref *ref = ga0->ref;
				bool		pd = false, w = ref->aggfnoid == F_MODE && ga0->arg[0].varies, pc = ga0->arg[0].varies && sift_agg_pct_cont_of(ref, &pd), pdisc = !pc && ga0->arg[0].varies && sift_agg_pct_disc_of(ref, &pd);
				SiftCut		cut = (pc || pdisc) || ga0->distinct ? (SiftCut) {SIFT_CUT_NONE, 0} : sift_agg_cut_of(ref);
				io->out[1] = s1_f64_u64((pc || pdisc) ? DatumGetFloat8(linitial_node(Const, ref->aggdirectargs)->constvalue) : 0.0);
				io->out[2] = (uint64) (uint32) cut.kind | ((uint64) (uint32) cut.n << 32);
				io->out[3] = S1_U(ga0->ordered && !w && !pc && !pdisc ? NIL : ref->aggdistinct ? ref->aggdistinct : ref->aggorder);
				return (uint32) w | ((uint32) pc << 1) | ((uint32) pdisc << 2) | ((uint32) pd << 3) | ((uint32) ((pc || pdisc) && ga0->arg[0].typid == FLOAT8OID) << 4) | ((uint32) ga0->distinct << 5) | ((uint32) ga0->rbyval << 6);
			}
		case 8:
			if (io->i[1] <= 1)
				return io->i[1] == 0 ? (a3 = S1_U(MemoryContextSwitchTo(ga->cx->ecxt_per_tuple_memory)), a4 = (uint64) datumCopy((Datum) a2, ga->tbyval, ga->tlen), MemoryContextSwitchTo(S1_P(MemoryContext, a3)), a4)
					: S1_V(ga->tfc->args[a2].value = (Datum) a3, ga->tfc->args[a2].isnull = a4 != 0);
			{
				AggAcc	   *acc = S1_P(AggAcc *, a2);
				FunctionCallInfo fc = io->i[1] == 2 ? ga->tfc : ga->cfc;
				Datum		ov = (Datum) acc->v0, nv;
				bool		nl = false;
				fc->args[0].value = ov;
				fc->args[0].isnull = (a5 & AGGGEN_NULL) != 0;
				if (io->i[1] == 3)
				{
					fc->args[1].value = (Datum) a3;
					fc->args[1].isnull = a4 != 0;
				}
				nv = s1_gen_invoke(gen, ga, fc, false, true, &nl);
				s1_gen_keep_state(ga, acc, (int64) a5, ov, nv, nl);
				if (io->i[1] == 3)
					ResetExprContext(gen->tmp);
				return 0;
			}
		case 9:
			if (io->i[1] == 0)
			{
				bool		an = (S1_P(AggAcc *, a2)->n & AGGGEN_NULL) != 0;
				if (!ga->has_final)
					return (io->out[1] = an, io->out[2] = 0, (uint64) S1_P(AggAcc *, a2)->v0);
				ga->ffc->args[0].value = MakeExpandedObjectReadOnly((Datum) S1_P(AggAcc *, a2)->v0, an, ga->tlen);
				ga->ffc->args[0].isnull = an;
				return (io->out[1] = an, io->out[2] = 1, (uint64) ga->nfinal | ((uint64) ga->ndirect << 16) | ((uint64) ga->finalfn.fn_strict << 32));
			}
			if (io->i[1] == 1)
				return (ga->ffc->args[a2].value = (int) a2 <= ga->ndirect ? ga->dir[a2 - 1] : 0, ga->ffc->args[a2].isnull = (int) a2 <= ga->ndirect ? ga->dirnull[a2 - 1] : true);
			{
				bool		nl = false;
				Datum		res = s1_gen_invoke(gen, ga, ga->ffc, true, a4 != 0, &nl);
				if (!a4 && !nl && !ga->rbyval)
					res = datumCopy(res, ga->rbyval, ga->rlen);
				return (io->out[1] = nl, (uint64) res);
			}
		case 10:
			{
				MemoryContext old = MemoryContextSwitchTo(gen->tmp->ecxt_per_tuple_memory);
				bool		nl = false;
				if (io->i[1] == 0)
				{
					SiftHugeBytes *buf = S1_P(SiftHugeBytes *, a3);
					if (ga->sfc)
					{
						bytea	   *r;
						uint32		len;
						ga->sfc->args[0].value = (Datum) a2;
						ga->sfc->args[0].isnull = false;
						r = DatumGetByteaPP(s1_gen_invoke(gen, ga, ga->sfc, false, false, &nl));
						len = VARSIZE_ANY(r);
						sift_hbytes_put(buf, &len, sizeof(len));
						sift_hbytes_put(buf, r, len);
					}
					else
					{
						Size		sz = datumEstimateSpace((Datum) a2, false, ga->tbyval, ga->tlen);
						uint32		len = (uint32) sz;
						char	   *at;
						sift_hbytes_put(buf, &len, sizeof(len));
						at = (char *) sift_hbytes_room(buf, sz);
						datumSerialize((Datum) a2, false, ga->tbyval, ga->tlen, &at);
						buf->len += sz;
					}
					return (MemoryContextSwitchTo(old), ResetExprContext(gen->tmp), 0ULL);
				}
				{
					const char *tail = S1_P(const char *, a2), *at;
					uint32		len;
					Datum		v;
					memcpy(&len, tail, sizeof(len));
					tail += sizeof(len);
					if (ga->dfc)
					{
						ga->dfc->args[0].value = PointerGetDatum(memcpy(palloc(len), tail, len));
						ga->dfc->args[1].value = 0;
						ga->dfc->args[0].isnull = ga->dfc->args[1].isnull = false;
						v = s1_gen_invoke(gen, ga, ga->dfc, false, false, &nl);
					}
					else
					{
						at = tail;
						v = datumRestore((char **) &at, &nl);
					}
					return (MemoryContextSwitchTo(old), io->out[1] = S1_U(tail + len), (uint64) v);
				}
			}
		default:
			if (sub == 12)
			{
				bool		nl = false;
				Datum		d = s1_gen_col_datum(S1_P(const AggGenCol *, a0), S1_P(const SiftVec *, a1), (uint16) a2, &nl);
				return (io->out[1] = nl, (uint64) d);
			}
			if (sub == 1)
			{
				AggState   *as = makeNode(AggState);
				return (as->tmpcontext = S1_P(ExprContext *, a0), S1_U(as));
			}
			if (sub == 11)
			{
				SiftAggGroup *g = S1_P(SiftAggGroup *, a0);
				if (io->i[1] < 0)
					return (uint64) g->nsets;
				if (io->i[1] == 0)
					return (io->out[1] = S1_U(&g->set[a1].plain[a2]), io->out[2] = g->set[a1].ht.capacity, io->out[3] = g->off[a2], (uint64) g->set[a1].nk | ((uint64) g->set[a1].plain_row << 32));
				{
					uint32		nx = sift_ht_next_occupied(&g->set[a1].ht, (uint32) a2);
					return nx < g->set[a1].ht.capacity ? (io->out[1] = nx, S1_U(sift_ht_ext(&g->set[a1].ht, &g->set[a1].ht.slots[nx]) + a3)) : 0ULL;
				}
			}
			return sub == 4 ? (io->i[1] == 0 ? (io->out[1] = (uint64) ga0->rbyval | ((uint64) (uint16) ga0->rlen << 16) | ((uint64) ga0->initnull << 32), io->out[2] = ga0->transtype, io->out[3] = (uint64) ga0->strict | ((uint64) ga0->combinefn.fn_strict << 1) | ((uint64) ga0->has_combine << 2) | ((uint64) (ga0->sfc && ga0->dfc) << 3), S1_U(ga0->sort)) : io->i[1] == 1 ? (io->out[1] = S1_U(ga0->mode), io->out[2] = ga0->nsid, io->out[3] = (uint64) ga0->initval, S1_U(ga0->dir)) : io->i[1] == 2 ? S1_V(ga0->dir[a1] = (Datum) a2, ga0->dirnull[a1] = a3 != 0) : io->i[1] == 3 ? S1_V(ga0->hll_vec = sift_approx_vec_ok(ga0)) : io->i[1] == 4 ? S1_V(ga0->nsid = (uint32) a1) : io->i[1] == 5 ? (ga0->mode ? S1_V(agg_mode_free(ga0->mode)) : 0ULL, ga0->sort = NULL, ga0->mode = NULL, 0ULL) : io->i[1] == 6 ? S1_V(ga0->sort = S1_P(AggGenSort *, a1), ga0->mode = agg_mode_new(ga0, S1_P(MemoryContext, a2), (int) a3)) : S1_U(ga0->cx))
				: sub == 6 ? (io->out[1] = (uint64) S1_P(const SortGroupClause *, a0)->sortop | ((uint64) S1_P(const SortGroupClause *, a0)->eqop << 32), io->out[2] = S1_U(get_sortgroupref_tle(S1_P(const SortGroupClause *, a0)->tleSortGroupRef, S1_P(List *, a1))->expr), io->out[3] = S1_P(const SortGroupClause *, a0)->nulls_first, S1_U(get_sortgroupref_tle(S1_P(const SortGroupClause *, a0)->tleSortGroupRef, S1_P(List *, a1))))
				: sub == 13 ? S1_V(sift_approx_fold_vec_row(ga0, S1_P(AggAcc *, a1), S1_P(const SiftVec *, a2), (uint16) a3))
				: sub == 14 ? agg_osa_takes(ga0, S1_P(const bool *, a1))
				: sub == 15 ? agg_mode_take(ga0, (uint32) a1, (Datum) a2)
				: sub == 16 ? VARATT_IS_EXTERNAL_EXPANDED(DatumGetPointer((Datum) a0))
				: sub == 17 ? agg_osa_put(ga, (uint32) a2, S1_P(AggAcc *, a3), S1_P(SiftHugeBytes *, a4))
				: sub == 18 ? S1_U(agg_osa_take(gen, ga, S1_P(AggAcc *, a2), S1_P(const char *, a3)))
				: sub == 19 ? S1_V(agg_osa_release(ga0), ReScanExprContext(ga0->cx))
				: sub == 20 ? S1_V(agg_osa_hold(gen, ga), ga->nsid = 0)
				: sub == 21 ? S1_V(agg_mode_finish(gen, ga, S1_P(AggAcc **, a2), (uint32) a3))
				: get_opcode((Oid) a0);
	}
}

static uint64
s1_star_leaves_leaf_op(S1Io *io)
{
	int64		sub = io->i[0];
	uint64		a0 = io->a[0], a1 = io->a[1], a2 = io->a[2], a3 = io->a[3], a4 = io->a[4];
	switch (sub)
	{
		case 0:
			{
				PlanState  *ps = S1_P(PlanState *, a0);
				int			kind = !ps || ps->initPlan || ps->subPlan || ps->plan->initPlan ? 0 : IsA(ps, SeqScanState) ? 1 : IsA(ps, IndexScanState) ? 2 : IsA(ps, BitmapHeapScanState) ? 3 : IsA(ps, IndexOnlyScanState) ? 4 : 0;
				const Scan *sc = kind ? (const Scan *) ps->plan : NULL;
				Relation	heap = kind ? ((ScanState *) ps)->ss_currentRelation : NULL;
				const RangeTblEntry *rte = heap ? exec_rt_fetch(sc->scanrelid, ps->state) : NULL;
				Oid			vo = rte && rte->perminfoindex > 0 ? getRTEPermissionInfo(ps->state->es_rteperminfos, (RangeTblEntry *) rte)->checkAsUser : InvalidOid;
				if (!heap || rte->rtekind != RTE_RELATION || rte->security_barrier || rte->securityQuals != NIL || check_enable_rls(RelationGetRelid(heap), vo, true) == RLS_ENABLED || (OidIsValid(vo) && check_enable_rls(RelationGetRelid(heap), InvalidOid, true) == RLS_ENABLED))
					return 0;
				return (io->out[1] = S1_U(heap), io->out[2] = S1_U(RelationGetDescr(heap)), io->out[3] = S1_U(sc->plan.targetlist), (uint64) kind | ((uint64) sc->scanrelid << 8) | ((uint64) (uint32) FirstLowInvalidHeapAttributeNumber << 32));
			}
		case 1:
			{
				PlanState  *ps = S1_P(PlanState *, a0);
				const Scan *sc = (const Scan *) ps->plan;
				if (io->i[1] == 2)
					return (!((const IndexScanState *) ps)->iss_RelationDesc || ((const IndexScan *) sc)->indexorderby) ? 0 : (io->out[1] = S1_U(((const IndexScan *) sc)->indexqualorig), io->out[2] = S1_U(sc->plan.qual), io->out[3] = ((const IndexScan *) sc)->indexid, S1_U(((const IndexScanState *) ps)->iss_RelationDesc));
				if (io->i[1] == 3)
					return (io->out[1] = S1_U(((const BitmapHeapScan *) sc)->bitmapqualorig), io->out[2] = S1_U(sc->plan.qual), S1_U(ps->lefttree));
				if (io->i[1] == 4)
					return (!((const IndexOnlyScanState *) ps)->ioss_RelationDesc || ((const IndexOnlyScan *) sc)->indexorderby) ? 0 : (io->out[1] = S1_U(((const IndexOnlyScan *) sc)->indextlist), io->out[2] = S1_U(((const IndexOnlyScan *) sc)->indexqual), io->out[3] = S1_U(((const IndexOnlyScan *) sc)->recheckqual), S1_U(((const IndexOnlyScanState *) ps)->ioss_RelationDesc));
				return S1_U(sc->plan.qual);
			}
		case 2:
			{
				const PlanState *bm = S1_P(const PlanState *, a0);
				if (!bm || bm->initPlan || bm->subPlan)
					return 0;
				if (IsA(bm, BitmapIndexScanState))
					return (io->out[1] = S1_U(((const BitmapIndexScanState *) bm)->biss_RelationDesc), 1ULL);
				if (IsA(bm, BitmapAndState) || IsA(bm, BitmapOrState))
					return (io->out[1] = S1_U(IsA(bm, BitmapOrState) ? ((const BitmapOrState *) bm)->bitmapplans : ((const BitmapAndState *) bm)->bitmapplans), io->out[2] = (uint64) (IsA(bm, BitmapOrState) ? ((const BitmapOrState *) bm)->nplans : ((const BitmapAndState *) bm)->nplans), IsA(bm, BitmapOrState) ? 3ULL : 2ULL);
				return 0;
			}
		case 4:
			if (io->i[1] == 1)
			{
				Relation	ix = index_open((Oid) a0, AccessShareLock);
				return (io->out[1] = ix->rd_index->indisvalid && !RelationGetIndexPredicate(ix), S1_U(ix));
			}
			return io->i[1] == 0 ? (sift_store_ops_for_oid((Oid) a0, a1 != 0) ? (io->out[1] = strcmp(sift_store_ops_for_oid((Oid) a0, a1 != 0)->name, "f1") == 0, 1ULL) : 0ULL)
				: io->i[1] == 2 ? S1_V(sift_agg_input_init_rel(S1_P(SiftAggInput *, a2), S1_P(Relation, a3)))
				: io->i[1] == 3 ? S1_V(sift_agg_input_init_table(S1_P(SiftAggInput *, a2), S1_P(Relation, a3)))
				: io->i[1] == 4 ? S1_V(index_close(S1_P(Relation, a2), AccessShareLock))
				: S1_V(table_close(S1_P(Relation, a2), AccessShareLock));
		case 5:
			{
				Relation	r = a1 ? table_open((Oid) a0, AccessShareLock) : index_open((Oid) a0, AccessShareLock);
				sift_agg_source_enter(r, a1 != 0, S1_P(EState *, a2)->es_snapshot);
				return (io->out[1] = S1_U(sift_agg_rel_open(S1_P(EState *, a2), S1_P(SiftAggInput *, a3), S1_P(const SiftAggVexpr *, a4), false)), S1_U(r));
			}
		default:
			if (sub == 6)
			{
				Bitmapset  *atts = S1_P(Bitmapset *, a2);
				return (pull_varattnos(S1_P(Node *, a0), (Index) a1, &atts), S1_U(atts));
			}
			return sub == 3 ? (uint64) (int64) sift_agg_input_add_value(S1_P(SiftAggInput *, a0), makeVar(1, (AttrNumber) io->i[1], TupleDescAttr(S1_P(TupleDesc, a1), (int) io->i[1] - 1)->atttypid, TupleDescAttr(S1_P(TupleDesc, a1), (int) io->i[1] - 1)->atttypmod, TupleDescAttr(S1_P(TupleDesc, a1), (int) io->i[1] - 1)->attcollation, 0))
				: sub == 7 ? S1_U(RelationGetIndexPredicate(S1_P(Relation, a0)))
				: sub == 8 ? S1_U(RelationGetIndexList(S1_P(Relation, a0)))
				: sub == 9 ? (uint64) list_nth_oid(S1_P(const List *, a0), (int) io->i[1])
				: sub == 10 ? (uint64) RelationGetRelid(S1_P(Relation, a0))
				: sub == 11 ? S1_V(sift_agg_input_bind(S1_P(SiftAggInput *, a0), S1_P(EState *, a1)))
				: sub == 12 ? S1_P(SiftAggSource *, a0)->next(S1_P(SiftAggSource *, a0), S1_P(SiftAggBatch *, a1))
				: sub == 13 ? S1_V(S1_P(SiftAggSource *, a0)->raise(S1_P(SiftAggSource *, a0), (int) a1, a2))
				: sub == 14 ? S1_V(S1_P(SiftAggSource *, a0)->close(S1_P(SiftAggSource *, a0)))
				: sub == 15 ? S1_U(S1_P(const PlanState *, a0)->state)
				: sub == 16 ? S1_U(S1_P(const EState *, a0)->es_param_list_info)
				: sub == 17 ? (uint64) ((const IndexOnlyScan *) S1_P(const PlanState *, a0)->plan)->indexid
				: S1_U(S1_P(const EState *, a0)->es_query_cxt);
	}
}

static uint64
s1_star_lazy_leaf_op(S1Io *io)
{
	int64		sub = io->i[0];
	uint64		a0 = io->a[0], a1 = io->a[1], a2 = io->a[2], a3 = io->a[3], a4 = io->a[4], a5 = io->a[5];
	SiftStarLazy *lz = S1_P(SiftStarLazy *, a0);
	switch (sub)
	{
		case 0:
			{
				PlanState  *ps = S1_P(PlanState *, a0);
				const Plan *pl = ps->plan;
				uint8		tag = IsA(pl, IndexScan) ? 1 : IsA(pl, IndexOnlyScan) ? 2 : IsA(pl, SeqScan) ? 3 : IsA(pl, BitmapHeapScan) ? 4 : IsA(pl, NestLoop) ? 5 : IsA(pl, Limit) ? 6 : (IsA(pl, Sort) || IsA(pl, IncrementalSort)) ? 7 : IsA(pl, Result) ? 8 : IsA(pl, Memoize) ? 9 : IsA(pl, SubqueryScan) ? 10 : IsA(pl, Unique) ? 11 : 0;
				const Const *cnt = tag == 6 ? (const Const *) ((const Limit *) pl)->limitCount : NULL;
				uint8		fl = (uint8) (pl->qual != NIL) | (tag == 5 && ((const NestLoop *) pl)->join.jointype == JOIN_INNER && !((const NestLoop *) pl)->join.joinqual ? 2 : 0) | (tag == 6 && !((const Limit *) pl)->limitOffset && ((const Limit *) pl)->limitOption == LIMIT_OPTION_COUNT && cnt && IsA(cnt, Const) && cnt->consttype == INT8OID && !cnt->constisnull && DatumGetInt64(cnt->constvalue) == 1 ? 4 : 0) | (tag == 8 && ((const Result *) pl)->resconstantqual ? 8 : 0);
				return (io->out[1] = S1_U(outerPlanState(ps)), io->out[2] = S1_U(innerPlanState(ps)), io->out[3] = IsA(ps, SubqueryScanState) ? S1_U(((SubqueryScanState *) ps)->subplan) : 0, (uint64) tag | ((uint64) fl << 8) | ((uint64) (IsA(ps, SubqueryScanState) ? ((const SubqueryScan *) pl)->scan.scanrelid : 0) << 16));
			}
		case 1:
			{
				PlanState  *ps = S1_P(PlanState *, a0);
				if (io->i[1] == 3)
				{
					const Scan *sc = (const Scan *) ps->plan;
					return IsA(sc, IndexOnlyScan) ? (io->out[1] = S1_U(((const IndexOnlyScan *) sc)->indexqual), io->out[2] = S1_U(((const IndexOnlyScan *) sc)->indextlist), io->out[3] = (uint64) (uint32) ((const IndexOnlyScan *) sc)->indexorderdir, S1_U(((IndexOnlyScanState *) ps)->ioss_RelationDesc))
						: IsA(sc, IndexScan) ? (io->out[1] = S1_U(((const IndexScan *) sc)->indexqualorig), io->out[2] = S1_U(sc->plan.qual), io->out[3] = (uint64) (uint32) ((const IndexScan *) sc)->indexorderdir, S1_U(((IndexScanState *) ps)->iss_RelationDesc))
						: IsA(sc, BitmapHeapScan) ? (io->out[1] = S1_U(((const BitmapHeapScan *) sc)->bitmapqualorig), io->out[2] = S1_U(sc->plan.qual), io->out[3] = (outerPlanState(ps) && IsA(outerPlanState(ps), BitmapIndexScanState)) ? S1_U(((BitmapIndexScanState *) outerPlanState(ps))->biss_RelationDesc) : 0, 0ULL)
						: (io->out[2] = S1_U(sc->plan.qual), 0ULL);
				}
				return io->i[1] == 0 ? S1_U(get_tle_by_resno(ps->plan->targetlist, (AttrNumber) a1))
					: io->i[1] == 1 ? (IsA(ps, CustomScanState) && sift_has_agg_spec((const CustomScan *) ps->plan) && ((const SiftAggState *) ps)->spec->nord > 0 && ((const SiftAggState *) ps)->nsources == 1 && ((const SiftAggState *) ps)->sources[0].ops && ((const SiftAggState *) ps)->sources[0].ops->preagg && ((const SiftAggState *) ps)->sources[0].ops->preagg->keeps_cubes && ((const SiftAggState *) ps)->sources[0].ops->preagg->keeps_cubes(((const SiftAggState *) ps)->spec->relid, ((const SiftAggState *) ps)->spec->is_table))
					: io->i[1] == 2 ? (io->out[1] = S1_U(((const NestLoop *) ps->plan)->nestParams), io->out[2] = S1_U(((ScanState *) ps)->ss_currentRelation), (uint64) ((const Scan *) ps->plan)->scanrelid)
					: io->i[1] == 4 ? (io->out[1] = S1_U(((const Sort *) ps->plan)->sortColIdx), io->out[2] = S1_U(((const Sort *) ps->plan)->sortOperators), io->out[3] = S1_U(((const Sort *) ps->plan)->collations), (uint64) (uint32) ((const Sort *) ps->plan)->numCols)
					: io->i[1] == 5 ? S1_U(((const Sort *) ps->plan)->nullsFirst)
					: io->i[1] == 6 ? (io->out[1] = S1_U(((const Unique *) ps->plan)->uniqColIdx), (uint64) (uint32) ((const Unique *) ps->plan)->numCols)
					: (io->out[1] = ((const NestLoopParam *) S1_P(const void *, a0))->paramval->varattno, (uint64) (uint32) ((const NestLoopParam *) S1_P(const void *, a0))->paramno);
			}
		case 2:
			{
				Relation	ix = S1_P(Relation, a0);
				if (io->i[1] == 4)
				{
					Oid			opr = get_opfamily_member(ix->rd_opfamily[a1], ix->rd_opcintype[a1], (Oid) a2, (StrategyNumber) a3);
					return OidIsValid(opr) ? get_opcode(opr) : OidIsValid((opr = get_opfamily_member(ix->rd_opfamily[a1], (Oid) a2, (Oid) a2, (StrategyNumber) a3))) ? get_opcode(opr) : InvalidOid;
				}
				return io->i[1] == 0 ? (io->out[1] = S1_U(ix->rd_index->indkey.values), io->out[2] = S1_U(ix->rd_indoption), io->out[3] = S1_U(ix->rd_indcollation), (uint64) (uint32) ix->rd_index->indnkeyatts | ((uint64) (ix->rd_rel->relam == BTREE_AM_OID && ix->rd_index->indisvalid && ix->rd_index->indisready) << 32))
					: io->i[1] == 1 ? (io->out[1] = S1_U(RelationGetIndexExpressions(ix)), S1_U(ix->rd_opfamily))
					: io->i[1] == 2 ? sift_star_lazy_match_index_keys_at(ix, (int) a1, (int) a2, S1_P(const AttrNumber *, a3), S1_P(const Oid *, a4), S1_P(const Oid *, a5), S1_P(AttrNumber *, io->i[2]), S1_P(RegProcedure *, io->i[3]))
					: io->i[1] == 3 ? sift_star_lazy_match_const_col(ix, (int) a1, S1_P(const Node *, a2), (Index) a3, S1_P(List *, a4), S1_P(ScanKeyData *, a5))
					: (io->out[1] = s1_f64_u64(ix->rd_rel->reltuples), (uint64) RelationGetNumberOfBlocks(ix));
			}
		case 3:
			if (io->i[1] == 0)
			{
				lz->tb_ssup[a1] = (SortSupportData) {.ssup_cxt = lz->cx, .ssup_collation = (Oid) a3, .ssup_nulls_first = a4 != 0};
				return S1_V(PrepareSortSupportFromOrderingOp((Oid) a2, &lz->tb_ssup[a1]));
			}
			if (io->i[1] == 2)
			{
				lz->slot = table_slot_create(lz->heap, NULL);
				lz->best_slot = lz->spec.ntb > 0 ? table_slot_create(lz->heap, NULL) : NULL;
				if (lz->qual)
				{
					lz->econtext = CreateStandaloneExprContext();
					lz->econtext->ecxt_scantuple = lz->slot;
					lz->econtext->ecxt_param_list_info = S1_P(PlanState *, a1)->state->es_param_list_info;
				}
				lz->memo_cap = LAZY_MEMO_INIT;
				lz->memo = palloc0(LAZY_MEMO_INIT * sizeof(LazyMemoEntry));
				lz->memo_arena_cap = 1024;
				lz->memo_arena = palloc(1024);
				if (a4)
					sift_agg_exec_detach_bypassed(S1_P(PlanState *, a1));
				return S1_U(&lz->rd.shape);
			}
			if (io->i[1] == 3)
			{
				if (lz->iscan)
					index_endscan(lz->iscan);
				if (lz->range_iscan)
					index_endscan(lz->range_iscan);
				if (lz->slot)
					ExecDropSingleTupleTableSlot(lz->slot);
				if (lz->best_slot)
					ExecDropSingleTupleTableSlot(lz->best_slot);
				if (lz->econtext)
					FreeExprContext(lz->econtext, true);
				if (lz->close_index && lz->index)
					index_close(lz->index, AccessShareLock);
				return S1_V(MemoryContextDelete(lz->cx));
			}
			return io->i[1] == 1 ? (io->out[1] = S1_U(&lz->spec), io->out[2] = S1_U(lz->spec.qual_nodes), io->out[3] = S1_U(&lz->rd), S1_U(lz->cx))
				: io->i[1] == 4 ? S1_V(sift_star_lazy_set_index(lz, S1_P(Relation, a1), S1_P(const AttrNumber *, a2), S1_P(const RegProcedure *, a3), (int) a4, S1_P(const ScanKeyData *, a5), (ScanDirection) io->i[2]))
				: io->i[1] == 5 ? (io->out[1] = S1_U(lz->idx_col), io->out[2] = S1_U(lz->key_eq_proc), io->out[3] = S1_U(lz->const_skey), S1_U(lz->pay_attnum))
				: io->i[1] == 6 ? S1_V(lz->heap = S1_P(Relation, a1), lz->index = S1_P(Relation, a2), lz->limit_ps = S1_P(PlanState *, a3), lz->iss_ps = S1_P(PlanState *, a4), lz->close_index = a5 != 0)
				: io->i[1] == 7 ? S1_V(lz->spec.qual_nodes = S1_P(List *, a1), lz->qual = S1_P(ExprState *, a2), lz->shared = S1_P(LazyShared *, a3), lz->shared_hit = a4 != 0, lz->shared_pay_mask = (uint32) a5)
				: io->i[1] == 8 ? (io->out[1] = S1_U(lz->col_to_key), io->out[2] = S1_U(lz->shared_pay_map), io->out[3] = S1_U(&lz->memo), (uint64) lz->npay | ((uint64) lz->shared_hit << 32))
				: io->i[1] == 9 ? S1_V(lz->can_range = true, lz->range_ge_proc = (RegProcedure) a1, lz->range_le_proc = (RegProcedure) a2)
				: io->i[1] == 10 ? (io->out[1] = S1_U(lz->snapshot), io->out[2] = S1_U(lz->index), io->out[3] = S1_U(lz->heap), S1_U(lz->probe_cx))
				: S1_U(MemoryContextAllocZero(S1_P(MemoryContext, a1), sizeof(SiftStarLazy)));
		case 5:
			{
				IndexScanDesc *sp = io->i[1] ? &lz->range_iscan : &lz->iscan;
				MemoryContext old = MemoryContextSwitchTo(lz->cx);
				if (!*sp)
				{
					*sp = sift_index_beginscan(lz->heap, lz->index, lz->snapshot, (int) a2);
					sift_index_scan_set_instrument(*sp, lz->iss_ps);
				}
				index_rescan(*sp, S1_P(ScanKeyData *, a1), (int) a2, NULL, 0);
				MemoryContextSwitchTo(old);
				if (lz->iss_ps && lz->iss_ps->instrument)
					lz->iss_ps->instrument->nloops += 1.0;
				if (lz->limit_ps && lz->limit_ps->instrument)
					lz->limit_ps->instrument->nloops += 1.0;
				if (lz->best_slot)
					ExecClearTuple(lz->best_slot);
				return 0;
			}
		case 6:
			if (io->i[1] == 1)
			{
				Oid			ty = (Oid) a3;
				const SiftStrView *sv = S1_P(const SiftStrView *, a5);
				Datum		d = ty == INT2OID ? Int16GetDatum((int16) a4) : ty == INT4OID ? Int32GetDatum((int32) a4) : (ty == TEXTOID || ty == VARCHAROID || ty == BPCHAROID) ? PointerGetDatum(cstring_to_text_with_len(sift_vstr_bytes(sv), sv->len)) : Int64GetDatum((int64) a4);
				ScanKeyInit(S1_P(ScanKeyData *, a0), (AttrNumber) a1, (StrategyNumber) (a2 & 0xffff), (RegProcedure) (a2 >> 16), d);
				return S1_V(S1_P(ScanKeyData *, a0)->sk_collation = (Oid) io->i[2]);
			}
			if (io->i[1] == 2)
			{
				bool		nl = false;
				Datum		v = slot_getattr(S1_P(TupleTableSlot *, a1), (int) a2, &nl);
				return S1_V(sift_star_put_cell(&lz->rd.pay[a4], v, nl, false, false, &S1_P(SiftStarRow *, a3)->pay_i[a4], &S1_P(SiftStarRow *, a3)->pay_p[a4], &S1_P(SiftStarRow *, a3)->pay_len[a4], &S1_P(SiftStarRow *, a3)->pay_null[a4]));
			}
			return io->i[1] == 0 ? (a3 = S1_U(MemoryContextSwitchTo(lz->cx)), a4 = index_getnext_slot(a1 ? lz->range_iscan : lz->iscan, (ScanDirection) a2, lz->slot), MemoryContextSwitchTo(S1_P(MemoryContext, a3)), a4)
				: io->i[1] == 3 ? (ItemPointerIsValid(S1_P(ItemPointerData *, a1)) && table_tuple_fetch_row_version(lz->heap, S1_P(ItemPointerData *, a1), lz->snapshot, lz->slot))
				: io->i[1] == 4 ? S1_V(*S1_P(ItemPointerData *, a1) = S1_P(TupleTableSlot *, a0)->tts_tid)
				: io->i[1] == 5 ? S1_V(lz->best_slot->tts_tid = lz->slot->tts_tid)
				: (uint64) sift_int_key((Oid) a0, (Datum) a1);
		default:
			if (sub == 4)
				return io->i[1] == 0 ? S1_V(lz->cx = S1_P(MemoryContext, a1), lz->dim_cx = S1_P(MemoryContext, a2), lz->probe_cx = S1_P(MemoryContext, a3), lz->snapshot = S1_P(PlanState *, a4)->state->es_snapshot, lz->orig_budget = a5)
					: io->i[1] == 1 ? (io->out[1] = S1_U(&lz->memo_cap), io->out[2] = S1_U(&lz->memo_used), io->out[3] = S1_U(&lz->memo_arena), S1_U(&lz->memo_arena_used))
					: io->i[1] == 2 ? (io->out[1] = S1_U(&lz->memo_arena_cap), io->out[2] = S1_U(lz->shared), io->out[3] = lz->orig_budget, (uint64) lz->can_range | ((uint64) lz->shared_pay_mask << 32))
					: io->i[1] == 3 ? S1_V(MemoryContextRegisterResetCallback(S1_P(MemoryContext, a0), memcpy(MemoryContextAllocZero(S1_P(MemoryContext, a0), sizeof(MemoryContextCallback)), &(MemoryContextCallback) {.func = S1_P(MemoryContextCallbackFunction, a2), .arg = S1_P(void *, a1)}, sizeof(MemoryContextCallback))))
					: io->i[1] == 4 ? (io->out[1] = S1_U(lz->slot), io->out[2] = S1_U(lz->best_slot), io->out[3] = S1_U(lz->qual), S1_U(lz->econtext))
					: io->i[1] == 5 ? (uint64) (int64) ApplySortComparator((Datum) a1, a2 != 0, (Datum) a3, a4 != 0, &lz->tb_ssup[a5])
					: io->i[1] == 6 ? S1_V(lz->npay = (int) a1)
					: ((uint64) (uint32) lz->rd.key[a1].cls | ((uint64) lz->rd.key[a1].native << 8) | ((uint64) (uint32) lz->rd.pay[a1].cls << 16));
			return sub == 7 ? agg_lookup_skip_unsafe(S1_P(PlanState *, a0), a1 != 0, S1_P(const struct SiftAggScanSrc *, a2))
				: sub == 8 ? S1_U(sift_star_lazy_resolve_ios_var(S1_P(PlanState *, a0), S1_P(const Var *, a1)))
				: sub == 9 ? S1_U(sift_star_lazy_rewrite_ios_expr(S1_P(Node *, a0), S1_P(void *, a1)))
				: sub == 10 ? predicate_implied_by(S1_P(List *, a0), S1_P(List *, a1), false)
				: sub == 11 ? lookup_type_cache((Oid) a0, TYPECACHE_EQ_OPR)->eq_opr
				: sub == 12 ? (uint64) get_op_opfamily_strategy((Oid) a0, S1_P(Relation, a1)->rd_opfamily[a2])
				: S1_V(sift_star_read_of(S1_P(const SiftAggExt *, a0), (int) io->i[1], a1, S1_P(StarRead *, a2)));
	}
}

static uint64
s1_star_run_leaf_op(S1Io *io)
{
	int64		sub = io->i[0];
	uint64		a0 = io->a[0], a1 = io->a[1], a2 = io->a[2], a3 = io->a[3], a4 = io->a[4], a5 = io->a[5];
	switch (sub)
	{
		case 0:
			{
				const SiftAggScanSrc *fs = S1_P(const SiftAggScanSrc *, a0);
				Relation	sm = (fs && fs->index && fs->ops && fs->ops->scope && fs->ops->scope->probe_members && ActiveSnapshotSet()) ? try_index_open((Oid) a1, AccessShareLock) : NULL;
				int64		kbuf[64], *skeys = NULL;
				int			nk;
				bool		ok;
				if (!sm)
					return 0;
				nk = sift_agg_route_keys(S1_P(const Const *, a2)->consttype, S1_P(const Const *, a2)->constvalue, kbuf, lengthof(kbuf), &skeys);
				ok = nk > 0 && fs->ops->scope->probe_members(fs->index, sm, (int) io->i[1], GetActiveSnapshot(), skeys, nk, S1_P(int64 *, a3), (int) a4, S1_P(bool *, a5));
				if (ok)
					pgstat_count_index_scan(sm);
				index_close(sm, NoLock);
				if (skeys && skeys != kbuf)
					pfree(skeys);
				return ok;
			}
		case 1:
			if (io->i[1] == 0)
			{
				SiftAggFirstRow *f = S1_P(SiftAggFirstRow *, a0);
				MemoryContext old = MemoryContextSwitchTo(f->ps->state->es_query_cxt);
				if (!f->qual)
					f->qual = ExecInitQual(S1_P(List *, a1), f->ps);
				io->out[1] = S1_U(table_slot_create(f->heap, NULL));
				io->out[2] = S1_U(MakeSingleTupleTableSlot(RelationGetDescr(f->heap), f->ps->scanops ? f->ps->scanops : &TTSOpsVirtual));
				io->out[3] = S1_U(sift_table_beginscan(f->heap, f->ps->state->es_snapshot, 0, NULL));
				return (MemoryContextSwitchTo(old), S1_U(CreateExprContext(f->ps->state)));
			}
			return io->i[1] == 1 ? table_scan_getnextslot(S1_P(TableScanDesc, a0), ForwardScanDirection, S1_P(TupleTableSlot *, a1))
				: (io->out[1] = S1_U(S1_P(SiftAggFirstRow *, a0)->qual), S1_V(table_endscan(S1_P(TableScanDesc, a1))));
		case 2:
			if (io->i[1] == 0)
			{
				SiftAggStarRun *r = S1_P(SiftAggStarRun *, a0);
				MemoryContext old = MemoryContextSwitchTo(r->qcx);
				PlanState  *ps = ExecInitNode(list_nth(((CustomScan *) r->css->ss.ps.plan)->custom_plans, (int) a1), r->css->ss.ps.state, 0);
				return (r->css->custom_ps = lappend(r->css->custom_ps, ps), MemoryContextSwitchTo(old), S1_U(ps));
			}
			return io->i[1] == 1 ? S1_U(S1_P(SiftAggStarRun *, a0)->css ? S1_P(SiftAggStarRun *, a0)->css->custom_ps : NIL)
				: io->i[1] == 2 ? (S1_P(SiftAggStarRun *, a0)->ps[a1] && S1_P(SiftAggStarRun *, a0)->ps[a1]->chgParam != NULL)
				: io->i[1] == 3 ? (S1_P(SiftAggStarRun *, a0)->ps[a1] && !sift_agg_subplan_is_quiet(S1_P(SiftAggStarRun *, a0)->ps[a1]->state->es_plannedstmt, S1_P(SiftAggStarRun *, a0)->ps[a1]->plan))
				: io->i[1] == 4 ? (S1_P(SiftAggStarRun *, a0)->ps[a1] && S1_P(SiftAggStarRun *, a0)->ps[a1]->plan ? s1_f64_u64(S1_P(SiftAggStarRun *, a0)->ps[a1]->plan->total_cost) : 0)
				: io->i[1] == 5 ? (S1_P(SiftAggStarRun *, a0)->ps[a1] && S1_P(SiftAggStarRun *, a0)->ps[a1]->plan ? (io->out[1] = (uint64) Max(S1_P(SiftAggStarRun *, a0)->ps[a1]->plan->plan_width, 0), s1_f64_u64(S1_P(SiftAggStarRun *, a0)->ps[a1]->plan->plan_rows)) : 0)
				: S1_V(S1_P(SiftAggPipe *, a1)->held = (uint32) a2);
		case 3:
			return io->i[1] == 0 ? S1_V(sift_star_shape_of(S1_P(const SiftAggExt *, a0), (int) a1, a2, S1_P(SiftStarShape *, a3)))
				: io->i[1] == 1 ? S1_V(sift_star_dim_free(S1_P(SiftStarDim *, a0)))
				: io->i[1] == 2 ? S1_V(sift_star_dim_finish(S1_P(SiftStarDim *, a0)))
				: io->i[1] == 3 ? sift_star_dim_add(S1_P(SiftStarDim *, a0), S1_P(const SiftStarRow *, a1))
				: io->i[1] == 4 ? sift_star_dim_add_key(S1_P(SiftStarDim *, a0), S1_P(const SiftStarRow *, a1))
				: io->i[1] == 5 ? sift_star_dim_peak_extra(S1_P(const SiftStarDim *, a0))
				: io->i[1] == 6 ? sift_star_dense_shape(S1_P(const SiftStarShape *, a0))
				: io->i[1] == 7 ? sift_star_take_row(S1_P(const SiftAggExt *, a0), (int) a1, S1_P(const StarRead *, a2), S1_P(TupleTableSlot *, a3), a4 != 0, S1_P(SiftStarRow *, a5))
				: io->i[1] == 8 ? sift_star_intersect_empty(S1_P(const SiftStarIntersectIn *, a0))
				: (uint64) sift_star_intersect_pushes(S1_P(const SiftStarIntersectIn *, a0), a1 ? SAGG_SRC_ATTR : SAGG_SRC_ELEM, a1 != 0, S1_P(int *, a2), a1 ? S1_P(const SiftAggXDim **, a3) : NULL, S1_P(const SiftStarDim **, a1 ? a4 : a3), S1_P(int *, a1 ? a5 : a4), S1_P(SiftStarPush *, a1 ? (uintptr_t) io->i[2] : a5));
		case 4:
			return io->i[1] == 0 ? S1_U(sift_star_radix_new(S1_P(MemoryContext, a0)))
				: io->i[1] == 1 ? S1_V(sift_star_radix_free(S1_P(SiftStarRadix *, a0)))
				: io->i[1] == 2 ? S1_V(sift_star_radix_put(S1_P(SiftStarRadix *, a0), S1_P(const SiftStarShape *, a1), S1_P(const SiftStarRow *, a2), a3 != 0))
				: io->i[1] == 3 ? S1_V(sift_star_radix_spill_dim(S1_P(SiftStarRadix *, a0), S1_P(const SiftStarDim *, a1), (uint32) a2))
				: io->i[1] == 4 ? sift_star_radix_fit(S1_P(SiftStarRadix *, a0), (uint32) a1, S1_P(const SiftStarShape *, a2), S1_P(SiftStarDim *, a3), (uint32) sift_limit(star_join_parts, STAR_MAX_PARTS), a4 != 0, S1_P(uint32 *, a5), S1_P(bool *, &io->out[1]))
				: io->i[1] == 5 ? sift_star_radix_load(S1_P(SiftStarRadix *, a0), (uint32) a1, S1_P(const SiftStarShape *, a2), S1_P(SiftStarDim *, a3), (a4 & 1) != 0, (a4 & 2) != 0, (a4 & 4) != 0, S1_P(bool *, &io->out[1]))
				: io->i[1] == 6 ? S1_V(sift_star_radix_stream_nulls(S1_P(SiftStarRadix *, a0), S1_P(const SiftStarShape *, a1), (int) a2, s1_star_emit_nulls, S1_P(void *, a3)))
				: (io->out[1] = (uint64) (S1_P(const SiftStarRadix *, a0)->parts != NULL), (uint64) S1_P(const SiftStarRadix *, a0)->nnull);
		case 5:
			return io->i[1] == 0 ? sift_agg_found_serves(S1_P(const SiftAggSpec *, a0), S1_P(const SiftAggFoundFact *, a1))
				: io->i[1] == 1 ? S1_U(sift_agg_found_open(S1_P(const SiftAggFoundFact *, a0), S1_P(const SiftAggExt *, a1), (int) a2, S1_P(PlanState *, a3), S1_P(MemoryContext, a4), S1_P(SiftAggFoundStats *, a5)))
				: io->i[1] == 2 ? S1_U(sift_agg_found_flat_map(S1_P(const char *, a0), S1_P(MemoryContext, a1)))
				: io->i[1] == 3 ? S1_V(*S1_P(SiftAggCol *, a1) = sift_agg_found_col(S1_P(const SiftAggFound *, a0)))
				: io->i[1] == 4 ? S1_U(sift_dimcache_keyed_open(S1_P(PlanState *, a0), S1_P(MemoryContext, a1)))
				: io->i[1] == 5 ? S1_U(sift_dimcache_keyed_next(S1_P(SiftKeyedDim *, a0)))
				: io->i[1] == 6 ? S1_V(sift_dimcache_keyed_close(S1_P(SiftKeyedDim *, a0)))
				: io->i[1] == 7 ? S1_U(sift_dimcache_try(S1_P(PlanState *, a0), S1_P(const SiftAggXDim *, a1), S1_P(const SiftStarShape *, a2), S1_P(MemoryContext, a3)))
				: io->i[1] == 8 ? sift_dimcache_find(S1_P(SiftDimTry *, a0), a1, S1_P(SiftStarDim *, a2))
				: io->i[1] == 9 ? sift_dimcache_stamped(S1_P(const SiftDimTry *, a0))
				: io->i[1] == 10 ? S1_U(sift_dimcache_read_cx(S1_P(SiftDimTry *, a0)))
				: sift_dimcache_keep(S1_P(SiftDimTry *, a0), S1_P(SiftStarDim *, a1));
		default:
			return io->i[1] == 0 ? S1_U(sift_agg_shared_dim_open(S1_P(PlanState *, a0), S1_P(const SiftAggXDim *, a1), S1_P(const SiftStarShape *, a2), S1_P(SiftStarDim *, a3), S1_P(bool *, &io->out[1])))
				: io->i[1] == 1 ? S1_V(sift_agg_shared_dim_abort(S1_P(SiftAggSharedDim *, a0)))
				: io->i[1] == 2 ? S1_U(sift_agg_shared_dim_cx(S1_P(SiftAggSharedDim *, a0)))
				: io->i[1] == 3 ? S1_V(sift_agg_shared_dim_publish(S1_P(SiftAggSharedDim *, a0), S1_P(SiftStarDim *, a1)))
				: io->i[1] == 4 ? S1_V(sift_mem_init(S1_P(SiftMemTracker *, a0), "agg_lookup", S1_P(MemoryContext, a1), false, SIFT_BUDGET_HASH_MEM, 1, 2))
				: io->i[1] == 5 ? S1_V(sift_mem_used(S1_P(SiftMemTracker *, a0)))
				: io->i[1] == 6 ? (a0 ? S1_V(sift_mem_trim_os()) : S1_V(sift_mem_release_os(a1)))
				: io->i[1] == 7 ? S1_V(sift_agg_budget_update(S1_P(SiftAggBudget *, a0), SIFT_AMEM_DIM, S1_P(uint64 *, a1), a2))
				: io->i[1] == 8 ? sift_agg_budget_room(S1_P(const SiftAggBudget *, a0), a1)
				: io->i[1] == 9 ? S1_V(sift_agg_pipe_finish(S1_P(SiftAggPipe *, a0)))
				: io->i[1] == 10 ? S1_V(S1_P(SiftAggPipe *, a0)->dim[a1] = S1_P(SiftStarDim *, a2), S1_P(SiftAggPipe *, a0)->found[a1] = S1_P(SiftAggFound *, a3), S1_P(SiftAggPipe *, a0)->nparts[a1] = (uint32) a4, S1_P(SiftAggPipe *, a0)->part[a1] = (uint32) a5)
				: io->i[1] == 11 ? (uint64) sift_limit(star_join_parts, STAR_MAX_PARTS)
				: io->i[1] == 12 ? (uint64) get_hash_memory_limit()
				: s1_f64_u64(S1_P(Relation, a0)->rd_rel->reltuples);
	}
}

static uint64
s1_exec_inner(uint32 op, S1Io *io)
{
	uint64		a0 = io->a[0], a1 = io->a[1], a2 = io->a[2], a3 = io->a[3], a4 = io->a[4], a5 = io->a[5];
	switch (op)
	{
		case 1:
			if (io->i[0] == 5)
			{
				CHECK_FOR_INTERRUPTS();
				return 0;
			}
			return io->i[0] == 0 ? (a0 ? S1_U(MemoryContextAlloc(S1_P(MemoryContext, a0), (Size) a1)) : S1_U(palloc((Size) a1)))
				: io->i[0] == 1 ? S1_U(MemoryContextAllocZero(S1_P(MemoryContext, a0), (Size) a1))
				: io->i[0] == 2 ? S1_V(MemoryContextReset(S1_P(MemoryContext, a0)))
				: io->i[0] == 3 ? (MemoryContextDelete(S1_P(MemoryContext, a0)), a1 ? S1_V(pfree(S1_P(void *, a1))) : 0ULL)
				: io->i[0] == 4 ? S1_U(sift_mem_allocset_create(S1_P(MemoryContext, a0), S1_P(const char *, a1)))
				: io->i[0] == 6 ? S1_U(AllocSetContextCreateInternal(S1_P(MemoryContext, a0), S1_P(const char *, a1), ALLOCSET_SMALL_SIZES))
				: io->i[0] == 7 ? S1_U(MemoryContextSwitchTo(S1_P(MemoryContext, a0)))
				: io->i[0] == 8 ? (uint64) MemoryContextMemAllocated(S1_P(MemoryContext, a0), a1 != 0)
				: io->i[0] == 9 ? S1_V(pfree(S1_P(void *, a0)))
				: io->i[0] == 11 ? S1_U(CurrentMemoryContext)
				: S1_U(MemoryContextAllocAligned(S1_P(MemoryContext, a0), (Size) a1, (Size) a2, (int) a3));
		case 2:
			if (io->i[0] == 8)
				return (io->out[1] = 0, (uint64) slot_getattr(S1_P(TupleTableSlot *, a0), (int) a1, S1_P(bool *, &io->out[1])));
			return io->i[0] == 0 ? S1_U(CreateTemplateTupleDesc((int) a0))
				: io->i[0] == 1 ? S1_V(TupleDescInitEntry(S1_P(TupleDesc, a0), (AttrNumber) a1, S1_P(const char *, a2), (Oid) a3, (int32) io->i[1], 0))
				: io->i[0] == 2 ? S1_V(TupleDescInitEntryCollation(S1_P(TupleDesc, a0), (AttrNumber) a1, (Oid) a2))
				: io->i[0] == 3 ? S1_V(sift_tupdesc_finalize(S1_P(TupleDesc, a0)))
				: io->i[0] == 4 ? S1_U(MakeSingleTupleTableSlot(S1_P(TupleDesc, a0), a1 ? &TTSOpsMinimalTuple : &TTSOpsVirtual))
				: io->i[0] == 5 ? S1_V(ExecDropSingleTupleTableSlot(S1_P(TupleTableSlot *, a0)))
				: io->i[0] == 6 ? S1_V(ExecClearTuple(S1_P(TupleTableSlot *, a0)))
				: io->i[0] == 7 ? S1_U(ExecStoreVirtualTuple(S1_P(TupleTableSlot *, a0)))
				: io->i[0] == 9 ? S1_V(S1_P(TupleTableSlot *, a0)->tts_values[a1] = (Datum) a2, S1_P(TupleTableSlot *, a0)->tts_isnull[a1] = a3 != 0)
				: io->i[0] == 10 ? S1_V(memset(S1_P(TupleTableSlot *, a0)->tts_isnull, true, S1_P(TupleTableSlot *, a0)->tts_tupleDescriptor->natts * sizeof(bool)))
				: io->i[0] == 11 ? S1_U(ExecCopySlot(S1_P(TupleTableSlot *, a0), S1_P(TupleTableSlot *, a1)))
				: io->i[0] == 12 ? S1_U(CreateTupleDescCopy(S1_P(TupleDesc, a0)))
				: io->i[0] == 13 ? S1_U(ExecTypeFromTL(S1_P(List *, a0)))
				: io->i[0] == 14 ? S1_U(ExecBuildProjectionInfo(S1_P(List *, a0), S1_P(ExprContext *, a1), S1_P(TupleTableSlot *, a2), S1_P(PlanState *, a3), S1_P(TupleTableSlot *, a4)->tts_tupleDescriptor))
				: io->i[0] == 16 ? (uint64) TupIsNull(S1_P(TupleTableSlot *, a0))
				: S1_U(ExecProject(S1_P(ProjectionInfo *, a0)));
		case 3:
			if (io->i[0] == 12)
			{
				struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer((Datum) a0));
				return (io->out[1] = (uint32) VARSIZE_ANY_EXHDR(t), S1_U(VARDATA_ANY(t)));
			}
			return io->i[0] == 0 ? (a0 ? S1_U(CreateExprContext(S1_P(PlanState *, a0)->state)) : S1_U(CreateStandaloneExprContext()))
				: io->i[0] == 1 ? S1_V(ResetExprContext(S1_P(ExprContext *, a0)))
				: io->i[0] == 2 ? S1_V(ReScanExprContext(S1_P(ExprContext *, a0)))
				: io->i[0] == 3 ? S1_V(FreeExprContext(S1_P(ExprContext *, a0), true))
				: io->i[0] == 4 ? S1_U(ExecInitExpr(S1_P(Expr *, a0), S1_P(PlanState *, a1)))
				: io->i[0] == 5 ? S1_U(ExecInitQual(S1_P(List *, a0), S1_P(PlanState *, a1)))
				: io->i[0] == 6 ? (io->out[1] = 0, (uint64) ExecEvalExprSwitchContext(S1_P(ExprState *, a0), S1_P(ExprContext *, a1), S1_P(bool *, &io->out[1])))
				: io->i[0] == 7 ? ExecQual(S1_P(ExprState *, a0), S1_P(ExprContext *, a1))
				: io->i[0] == 8 ? (uint64) datumCopy((Datum) a0, a1 != 0, (int16) (uint16) a2)
				: io->i[0] == 9 ? (uint64) datumGetSize((Datum) a0, a1 != 0, (int16) (uint16) a2)
				: io->i[0] == 11 ? ((a2 == 1 ? S1_V(S1_P(ExprContext *, a0)->ecxt_scantuple = S1_P(TupleTableSlot *, a1)) : a2 == 2 ? S1_V(S1_P(ExprContext *, a0)->ecxt_outertuple = S1_P(TupleTableSlot *, a1)) : 0ULL), io->out[1] = S1_P(ExprContext *, a0)->ecxt_per_tuple_memory->mem_allocated, S1_U(S1_P(ExprContext *, a0)->ecxt_per_tuple_memory))
				: io->i[0] == 13 ? S1_U(ExecProcNode(S1_P(PlanState *, a0)))
				: S1_V(ExecReScan(S1_P(PlanState *, a0)));
		case 4:
			if (io->i[0] == 2)
			{
				int			fn = 0;
				off_t		off = 0;
				return (BufFileTell(S1_P(BufFile *, a0), &fn, &off), io->out[1] = (uint64) off, (uint64) (uint32) fn);
			}
			return io->i[0] == 0 ? S1_U(BufFileCreateTemp(false))
				: io->i[0] == 1 ? S1_V(BufFileClose(S1_P(BufFile *, a0)))
				: io->i[0] == 3 ? (BufFileSeek(S1_P(BufFile *, a0), (int) a1, (off_t) a2, SEEK_SET) != 0)
				: io->i[0] == 4 ? S1_V(BufFileWrite(S1_P(BufFile *, a0), S1_P(void *, a1), (size_t) a2))
				: S1_V(BufFileReadExact(S1_P(BufFile *, a0), S1_P(void *, a1), (size_t) a2));
		case 5:
			if (io->i[0] == 0 || io->i[0] == 4 || io->i[0] == 5 || io->i[0] == 6)
			{
				if (io->i[0] == 0)
				{
					FmgrInfo   *fi = MemoryContextAllocZero(S1_P(MemoryContext, a0), sizeof(FmgrInfo));
					return (fmgr_info_cxt((Oid) a1, fi, S1_P(MemoryContext, a0)), S1_U(fi));
				}
				if (io->i[0] == 4)
				{
					SiftAggPgExpr *x = S1_P(SiftAggPgExpr *, a4);
					MemoryContext old = MemoryContextSwitchTo(x->result_cx ? x->result_cx : x->econtext->ecxt_per_tuple_memory);
					return (sift_agg_result_put((Oid) a0, S1_P(void *, a1), (uint16) a2, (Datum) a3), MemoryContextSwitchTo(old), 0ULL);
				}
				if (io->i[0] == 5)
				{
					SiftBatchSel heads;
					sift_agg_step_runs(S1_P(SiftAggStep *, a0), S1_P(const SiftVec *, a1), S1_P(const SiftBatchSel *, a2), &heads, S1_P(uint16 *, a4));
					return (memcpy(S1_P(uint64 *, a3), heads.mask, sizeof(heads.mask)), (uint64) heads.n_active);
				}
				{
					const Var  *col;
					return S1_V(sift_agg_step_open(S1_P(MemoryContext, a0), S1_P(const Node *, a1), SIFT_AGG_PGX_RELID, S1_P(SiftAggStep *, a2), &col));
				}
			}
			return io->i[0] == 1 ? DatumGetBool(FunctionCall2Coll(S1_P(FmgrInfo *, a0), (Oid) a1, (Datum) a2, (Datum) a3))
				: io->i[0] == 2 ? (io->out[1] = 0, (uint64) sift_agg_vec_datum(S1_P(const SiftVec *, a0), (uint16) a1, (Oid) a2, (int) (int32) a3, S1_P(bool *, &io->out[1])))
				: io->i[0] == 3 ? (uint64) sift_agg_native_datum(S1_P(const SiftVec *, a0), (uint16) a1, (Oid) a2, (int) (int32) a3)
				: io->i[0] == 7 ? (uint64) sift_agg_numeric_nan()
				: io->i[0] == 13 ? (uint64) Float8GetDatum(s1_u64_f64(a0))
				: io->i[0] == 14 ? S1_U(S1_P(SiftAggBqCol, a0)(S1_P(void *, a1), &(SiftAggInCol) {.attno = (int) a2, .typid = (Oid) a3, .scale = (int) io->i[1]}))
				: S1_U(S1_P(const SiftAggExec *, a0)->item[io->i[1]]);
		case 6:
			if (io->i[0] == 3)
			{
				const uint8 *raw = NULL;
				uint32		len = 0;
				return sift_bsort_next_raw(S1_P(SiftBlockSort *, a0), &raw, &len) ? (io->out[1] = S1_U(raw), 1ULL) : 0ULL;
			}
			return io->i[0] == 0 ? S1_U(sift_bsort_begin_raw(S1_P(MemoryContext, a0), a1, -1, false, true, S1_P(SiftBsRawCmp, a2), S1_P(void *, a3)))
				: io->i[0] == 1 ? S1_V(sift_bsort_put_raw(S1_P(SiftBlockSort *, a0), a1, S1_P(const void *, a2), (uint32) a3))
				: io->i[0] == 2 ? S1_V(sift_bsort_finish(S1_P(SiftBlockSort *, a0)))
				: io->i[0] == 4 ? S1_V(sift_bsort_skip(S1_P(SiftBlockSort *, a0), io->i[1]))
				: io->i[0] == 5 ? S1_U(sift_bsort_begin_tuple(S1_P(MemoryContext, a0), S1_P(TupleDesc, a1), (int) (io->i[1] & 0xffff), S1_P(const AttrNumber *, a2), S1_P(const Oid *, a3), S1_P(const Oid *, a4), S1_P(const bool *, a5), (uint64) (io->i[1] >> 16), -1, false))
				: io->i[0] == 6 ? S1_V(sift_bsort_put_slot(S1_P(SiftBlockSort *, a0), S1_P(TupleTableSlot *, a1)))
				: io->i[0] == 7 ? sift_bsort_get_slot(S1_P(SiftBlockSort *, a0), true, S1_P(TupleTableSlot *, a1))
				: io->i[0] == 8 ? S1_V(sift_bsort_end(S1_P(SiftBlockSort *, a0)))
				: io->i[0] == 9 ? S1_V(S1_P(AggPairFn, a0)(S1_P(void *, a1), (uint32) a2, (Datum) a3, (int64) a4))
				: io->i[0] == 10 ? S1_U(sift_rs_own(S1_P(MemoryContext, a0), S1_P(void *, a1), S1_P(void (*)(void *), a2)))
				: S1_V(S1_P(SiftRsOwned *, a0)->ptr = NULL);
		case 7: return s1_gen_leaf_op(io);
		case 20: return s1_star_leaves_leaf_op(io);
		case 22: return s1_star_lazy_leaf_op(io);
		case 23: return s1_star_run_leaf_op(io);
		case 50: return (sift_s1_hyb_exec_leaf(op, io), io->out[0]);
		default: return 0;
	}
}

SiftStatus
sift_s1_exec_leaf(uint32 op, S1Io *io, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;
	io->out[0] = io->out[1] = io->out[2] = io->out[3] = 0;
	if (op == 1 && io->i[0] == 5 && !InterruptPending)
		return SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st)
	{
		io->out[0] = s1_exec_inner(op, io);
	}
	SIFT_HOST_CATCH();
	return st;
}
