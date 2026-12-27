/*
 * host_pg/agg_plan_pg_executor.c - Thin PG Executor, Slot, ScanKey, Fmgr, RecFn,
 * Hybrid, Gen, Star-Exec, Unnest-Exec, Scope-Exec, and Join-Exec leaves
 * (called inside `sift_ap_op()`'s single `SIFT_HOST_TRY` boundary).
 */
/* check-memory: allow-allocs executor slots and buffers follow PG query context */
#include "postgres.h"

#include "access/visibilitymap.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_proc.h"
#include "optimizer/paths.h"
#include "optimizer/planner.h"

#include "agg/agg.h"
#include "agg/cscan.h"
#include "agg/explain.h"
#include "agg/gen/gen.h"
#include "agg/group/nan.h"
#include "catalog/index.h"
#include "agg/hybrid/int.h"
#include "agg/order/cut.h"
#include "agg/par/pg.h"
#include "agg/pg_exec.h"
#include "agg/star/lazy_int.h"
#include "agg/star/run_int.h"
#include "agg/unnest/jsonb.h"
#include "agg/win/carry.h"
#include "agg/win/window.h"
#include "col/scope/memo.h"
#include "core/catalog.h"
#include "core/dispatch.h"
#include "core/ring.h"
#include "host_pg/agg_plan_pg.h"

#define AP_C(T, x) ((const T *) (x))
#define AP_M(T, x) ((T *) (x))
#define AP_U2P(x) ((void *) (uintptr_t) (x))

extern void sift_rs_scope_route_cx_gone(void *cx);

#define AP_UNION_MEMO_N 8
typedef struct ApUnionMemberMemo
{
	SiftScopeMemoSlot memo;
	Oid			index;
	int32		ord;
	int64		key;
	SiftScopeLeg legs[2];
	SiftConnStamp stamp[SIFT_SCOPE_JOURNALS];
	uint32		n;
	int64	   *members;
} ApUnionMemberMemo;

static ApUnionMemberMemo ap_union_memo[AP_UNION_MEMO_N];
static SiftRing ap_union_memo_ring;
static SiftScopeMemoRing ap_union_memo_rg = SIFT_SCOPE_MEMO_RING(ap_union_memo);
static const SiftCacheKind ap_union_memo_kind = SIFT_SCOPE_MEMO_KIND("scope_union_members", &ap_union_memo_rg);
static bool ap_union_memo_reg = false;
static void ap_shared_route_gone_cb(void *arg) { sift_rs_scope_route_cx_gone(arg); }

typedef struct ApScopeShell
{
	CustomScanState css;
	void	   *rs;
} ApScopeShell;

static void
ap_un_raise_read(const void *arg, int col)
{
	sift_error_throw(((ErrorData *const *) arg)[col]);
}

static void
ap_recfn_open_body(SiftAggRecFn *f, Datum doc, MemoryContext cx, bool is_members)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	Jsonb	   *jb = is_members ? DatumGetJsonbP(doc) : NULL;
	JsonbValue	v;

	if (jb != NULL && JB_ROOT_IS_ARRAY(jb) && !JB_ROOT_IS_SCALAR(jb))
	{
		f->jb = jb;
		f->jrem = JB_ROOT_COUNT(jb);
		if (f->jrem > 0)
		{
			f->jit = JsonbIteratorInit(&jb->root);
			(void) JsonbIteratorNext(&f->jit, &v, true);
		}
		MemoryContextSwitchTo(old);
		return;
	}
	{
		LOCAL_FCINFO(fcinfo, 1);
		Datum		d;

		f->rsinfo = (ReturnSetInfo) {.type = T_ReturnSetInfo, .econtext = f->econtext, .expectedDesc = f->desc, .allowedModes = (int) SFRM_Materialize, .returnMode = SFRM_ValuePerCall, .isDone = ExprSingleResult};
		f->econtext->ecxt_per_query_memory = cx;
		f->flinfo.fn_mcxt = cx;
		f->flinfo.fn_extra = NULL;
		InitFunctionCallInfoData(*fcinfo, &f->flinfo, 1, InvalidOid, NULL, (Node *) &f->rsinfo);
		fcinfo->args[0] = (NullableDatum) {doc, false};
		d = FunctionCallInvoke(fcinfo);
		if (f->rsinfo.setResult == NULL && f->rsinfo.isDone == ExprMultipleResult)
		{
			Tuplestorestate *ts = tuplestore_begin_heap(false, false, work_mem);

			while (f->rsinfo.isDone == ExprMultipleResult)
			{
				ExecClearTuple(f->slot);
				f->slot->tts_values[0] = d;
				f->slot->tts_isnull[0] = fcinfo->isnull;
				tuplestore_puttupleslot(ts, ExecStoreVirtualTuple(f->slot));
				InitFunctionCallInfoData(*fcinfo, &f->flinfo, 1, InvalidOid, NULL, (Node *) &f->rsinfo);
				fcinfo->args[0] = (NullableDatum) {doc, false};
				d = FunctionCallInvoke(fcinfo);
			}
			f->rsinfo.setResult = ts;
			f->flinfo.fn_extra = NULL;
		}
	}
	MemoryContextSwitchTo(old);
}

static void
ap_e_recfn(SiftApArgs *a)
{
	int32		k = (int32) a->i[0];
	SiftAggRecFn *f = AP_M(SiftAggRecFn, a->p[0]);

	if (k == 4 && a->p[2] == NULL)
		ap_recfn_open_body(f, (Datum) a->u[0], (MemoryContext) a->p[1], a->i[1] != 0);
	else if (k == 4 || k == 9)
	{
		ErrorData  *volatile caught = NULL;

		SIFT_PG_TRY_QUIET();
		{
			if (k == 4)
				ap_recfn_open_body(f, (Datum) a->u[0], (MemoryContext) a->p[1], a->i[1] != 0);
			else
			{
				LOCAL_FCINFO(fcinfo, 1);

				InitFunctionCallInfoData(*fcinfo, &f->vfn, 1, InvalidOid, NULL, NULL);
				fcinfo->args[0] = (NullableDatum) {(Datum) a->u[0], false};
				(void) FunctionCallInvoke(fcinfo);
			}
		}
		SIFT_PG_CATCH_QUIET();
		{
			if (ERRCODE_TO_CATEGORY(geterrcode()) != ERRCODE_DATA_EXCEPTION)
				PG_RE_THROW();
			{
				MemoryContext old = MemoryContextSwitchTo((MemoryContext) a->p[1]);

				caught = CopyErrorData();
				MemoryContextSwitchTo(old);
				FlushErrorState();
				if (k == 4)
				{
					f->rsinfo.setResult = NULL;
					f->flinfo.fn_extra = NULL;
					f->jb = NULL;
					f->jit = NULL;
					f->jrem = 0;
				}
			}
		}
		SIFT_PG_END_TRY_QUIET();
		if (k == 4 && caught)
			*(ErrorData **) a->p[2] = caught;
		else if (k == 9)
			a->p[0] = caught;
	}
	else if (k == 10)
	{
		ErrorSaveContext es = {.type = T_ErrorSaveContext, .details_wanted = true};
		Datum		od = 0;
		bool		ok = InputFunctionCallSafe(&f->vin[a->i[1]], AP_M(char, a->p[1]), f->vio[a->i[1]], -1, (Node *) &es, &od);

		*a = (SiftApArgs) {.p = {es.error_data}, .u = {ok, (uint64) od}};
	}
	else if (k == 11)
	{
		LOCAL_FCINFO(fcinfo, 2);

		InitFunctionCallInfoData(*fcinfo, &f->vfn, 2, InvalidOid, NULL, NULL);
		fcinfo->args[0] = (NullableDatum) {(Datum) a->u[0], false};
		fcinfo->args[1] = (NullableDatum) {f->empty_path, false};
		a->u[1] = (uint64) FunctionCallInvoke(fcinfo);
		a->u[0] = !fcinfo->isnull;
	}
}

static void
ap_e_unnest_exec(uint32 op, SiftApArgs *a)
{
	int32		k = (int32) a->i[0];

	if (op == 402)
	{
		if (k == 6)
			a->p[0] = sift_agg_pipe_filter_raising(AP_C(SiftAggPipe, a->p[0]), (int (*) (void *, int)) a->p[1], a->p[2]);
		else if (k == 11)
			a->p[0] = (void *) ap_un_raise_read;
		else if (k == 12)
			sift_error_throw(AP_M(ErrorData, a->p[0]));
	}
	else if (op == 403 && k == 5)
		a->p[0] = ExecInitExtraTupleSlot(AP_M(EState, a->p[0]), (TupleDesc) a->p[1], &TTSOpsVirtual);
}

/* op 404: Irreducible PG Executor inline/vtable leaves (rest in Rust ap_host_e) */
static void
ap_e_pg_exec(SiftApArgs *a)
{
	uint64		sub = a->u[0];
	void	   *p0 = a->p[0], *p1 = a->p[1];

	if (sub == 3)
	{
		TupleTableSlot *s = ExecProcNode((PlanState *) p0);

		a->p[0] = s;
		a->u[0] = TupIsNull(s);
	}
	else if (sub == 6 || sub == 17)
	{
		bool		nl = false;

		if (sub == 6)
			a->u[2] = exprType((Node *) ((ExprState *) p0)->expr);
		a->u[0] = (uint64) (sub == 6 ? ExecEvalExprSwitchContext((ExprState *) p0, (ExprContext *) p1, &nl) : ExecEvalExpr((ExprState *) p0, (ExprContext *) p1, &nl));
		a->u[1] = nl;
	}
	else if (sub == 7)
	{
		ExprContext *ec = (ExprContext *) p1;
		TupleTableSlot *sv = ec->ecxt_scantuple;

		if (a->p[2] != NULL)
			ec->ecxt_scantuple = (TupleTableSlot *) a->p[2];
		a->u[0] = ExecQual((ExprState *) p0, ec);
		ec->ecxt_scantuple = sv;
	}
	else if (sub == 9)
		sift_cscan_rescan((CustomScanState *) p0);
	else if (sub == 10)
		ExecClearTuple((TupleTableSlot *) p0);
	else if (sub == 12)
		a->p[0] = ExecCopySlot((TupleTableSlot *) p0, (TupleTableSlot *) p1);
	else if (sub == 13)
		a->p[0] = ExecProject((ProjectionInfo *) p0);
	else if (sub == 14)
	{
		TupleTableSlot *s = (TupleTableSlot *) p0;

		if (a->i[0] != 0)
			slot_getallattrs(s);
		*a = (SiftApArgs) {.p = {s->tts_values, s->tts_isnull, s->tts_tupleDescriptor}, .u = {TupIsNull(s), s->tts_tupleDescriptor ? (uint64) s->tts_tupleDescriptor->natts : 0}};
	}
	else if (sub == 15)
	{
		bool		nl = false;

		a->u[0] = (uint64) slot_getattr((TupleTableSlot *) p0, (int) a->i[0], &nl);
		a->u[1] = nl;
	}
	else if (sub == 19)
		a->p[0] = MakeSingleTupleTableSlot((TupleDesc) p0, a->i[0] != 0 ? &TTSOpsMinimalTuple : &TTSOpsVirtual);
	else if (sub == 32)
	{
		ApScopeShell *sh = (ApScopeShell *) p0;

		if (a->i[0] != 0)
			sh->rs = p1;
		a->p[0] = sh->rs;
	}
	else if (sub == 33)
		a->p[0] = (void *) ap_shared_route_gone_cb;
}

/* op 405: Irreducible Scope exec leaves (rest in Rust ap_host_e) */
static void
ap_e_scope_exec(SiftApArgs *a)
{
	uint64		sub = a->u[0];
	uint64		b = a->u[1];
	const uint64 *in = (const uint64 *) a->p[2];
	void	   *p0 = a->p[0], *p1 = a->p[1];

	if (sub == 2)
	{
		if (b == 0)
			a->p[0] = &ap_union_memo[(int) a->i[0]];
		else if (b == 1)
		{
			ApUnionMemberMemo *m = (ApUnionMemberMemo *) p0;

			m->memo.used = sift_cache_tick();
			a->u[0] = sift_scope_changed(AP_U2P(in[0]), (int) in[1], m->stamp, AP_U2P(in[2]), 64, AP_U2P(in[3]), 1, NULL, AP_U2P(in[4])) == SIFT_CONN_OK;
		}
		else
		{
			ApUnionMemberMemo *m = p0 != NULL ? (ApUnionMemberMemo *) p0 : &ap_union_memo[SIFT_RING_SLOT(ap_union_memo_ring, AP_UNION_MEMO_N)];
			MemoryContext mcx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope union members");

			sift_scope_memo_register(&ap_union_memo_reg, &ap_union_memo_kind);
			a->p[0] = sift_scope_memo_publish(&m->memo, mcx) ? m : NULL;
			a->p[1] = mcx;
		}
	}
	else if (sub == 3)
	{
		if (b == 8)
			sift_agg_acc_combine(group_acc_op(p0), sift_agg_nan_op(p0), AP_U2P(in[0]), AP_U2P(in[1]));
		else
			sift_phase_visit(sift_resource_id(scope_members_lookup, member_pairs_visits, count));
		a->u[0] = 0;
	}
	else if (sub == 4)
	{
		const SiftAggCall *ac = (const SiftAggCall *) p0;
		AggAcc	   *acc = (AggAcc *) p1;
		const SiftVec *v = AP_U2P(in[0]);
		const uint16 r = (uint16) in[1];

		if (in[2] == 2)
		{
			fsum_add(acc, ((const double *) v->data)[r], sift_agg_nan_op(ac));
			a->u[1] = (uint64) (int64) fsum_top(acc);
			if (fsum_top(acc) >= 0)
				fsum_cols(acc, AP_U2P(in[3]));
			a->u[0] = 0;
		}
		else
			a->u[0] = in[2] == 0 ? ((sift_agg_agg_takes_nan(ac) ? 1ULL : 0ULL) | (group_sum_wide(ac) ? 2ULL : 0ULL) | (v != NULL && acc_nan_row(v, r) ? 4ULL : 0ULL) | (v != NULL && is_valid(v, r) ? 8ULL : 0ULL)) : in[2] == 1 ? (acc_wide_set_nan(acc), 0) : in[2] == 3 ? (fsum_set_cols(acc, AP_U2P(in[3])), 0) : in[2] == 4 ? (v->type == SVEC_NUM256 ? acc_wide_add_i256(acc, &((const SiftI256 *) v->data)[r]) : v->type == SVEC_NUM128 ? acc_wide_add_i128(acc, ((const SiftI128 *) v->data)[r]) : acc_wide_add_i64(acc, sift_vec_int(v, r)), 0) : in[2] == 5 ? (acc_wide_combine(acc, AP_U2P(in[3])), 0) : in[2] == 6 ? (acc_set_i128(acc, (SiftI128) {.lo = in[3], .hi = (int64) in[4]}), 0) : (uint64) sift_vec_int(group_sum_narrow(v), r);
	}
}

/* op 406: Irreducible Join exec leaves (rest in Rust ap_host_e) */
static void
ap_e_join_exec(SiftApArgs *a)
{
	uint64		sub = a->u[0];
	const uint64 *in = (const uint64 *) a->p[2];
	void	   *p0 = a->p[0], *p1 = a->p[1];

	if (sub == 10)
		a->p[0] = sift_asof_open((MemoryContext) p0, (SiftAsofSpec) {.dir = (SiftAsofDir) a->u[1], .strict = in[0] != 0}, (SiftAsofNext) p1, (SiftAsofRetain) a->p[3], AP_U2P(in[1]));
	else if (sub == 11)
	{
		SiftAsofHit h = sift_asof_probe((SiftAsofStream *) p0, a->i[0], (a->u[1] & 1) != 0, a->i[1], (a->u[1] & 2) != 0);

		*a = (SiftApArgs) {.u = {h.found, h.tag, (uint64) h.ts}};
	}
	else if (sub == 16)
		sift_phase_visit(sift_resource_id(agg_join_collect, small_side_visits, count));
	else if (sub == 17)
		sift_agg_explain((ExplainState *) p0, (const SiftAggExplainStats *) p1, sift_simd_level_name(sift_cpu.active), 0, 0);
	else if (sub == 18)
		*a = (SiftApArgs) {.u = {sift_catalog()->am, sift_catalog()->preagg_am, sift_catalog()->json_build_object_func, sift_db_has_extension()}};
}

/* ---- S1 Hybrid PG Hooks, CustomScan Vtables & Irreducible Exec Leaves (op 407) ---- */

extern void sift_ap_hyb_pathlist(PlannerInfo *r, RelOptInfo *rel, Index rti, RangeTblEntry *rte);
extern void sift_ap_hyb_upper_paths(PlannerInfo *r, UpperRelationKind s, RelOptInfo *in, RelOptInfo *out, void *ex);

typedef struct ApHybShell
{
	CustomScanState css;
	void	   *rs;
	SiftRsOwned *rs_owned;
	IndexInfo  *iinfo;
	TupleTableSlot *heapslot;
	ItemPointerData out_tid;
	SiftVis		vis;
	SiftPar		par;
	SiftHybridStore store;
	SiftStoreSchema tsch;
	Buffer		vmbuf;
	SiftMatchKeys matches;
	SiftPageMatch pm;
	SiftAggScanStats fstats;
	SiftAggParOwner owner;
	SiftAggParShape shape;
	SiftAggParEngine eng;
	SiftHybridStats stats, a_stats;
} ApHybShell;

static set_rel_pathlist_hook_type ap_prev_hyb_pathlist_hook;
static create_upper_paths_hook_type ap_prev_hyb_upper_hook;
static planner_hook_type ap_prev_hyb_planner_hook;
static bool ap_semi_planning = false;
static ApHybShell *ap_cur_par_shell;

void
sift_ap_s1_call(uint32 entry, S1Io *io)
{
	SIFT_RS_CALL(NULL, sift_rs_s1_call(entry, io, &_sift_eb));
}

static inline uint64
ap_s1_call(uint32 entry, uint64 a0, uint64 a1, uint64 a2, uint64 a3, uint64 a4, uint64 a5, int64 i0, int64 i1)
{
	S1Io		io = {.a = {a0, a1, a2, a3, a4, a5}, .i = {i0, i1}};

	sift_ap_s1_call(entry, &io);
	return io.out[0];
}

bool sift_ap_semi_planning(void) { return ap_semi_planning; }
static void ap_s1_star_emit_nulls(void *ctx, int d, const SiftStarDim *b) { sift_agg_pipe_unmatched(ctx, d, b); }

static text *
ap_hyb_index_text(void *arg)
{
	ApHybShell *sh = (ApHybShell *) arg;
	Datum		v[INDEX_MAX_KEYS];
	bool		nu[INDEX_MAX_KEYS];

	FormIndexDatum(sh->iinfo, sh->heapslot, sh->css.ss.ps.state, v, nu);
	return nu[0] ? NULL : DatumGetTextPP(v[0]);
}

static void ap_hyb_store_quals(void *a, SiftHybridSink s, void *sa) { (void) ap_s1_call(239, SIFT_U64_PTR(a), SIFT_U64_PTR(s), SIFT_U64_PTR(sa), 0, 0, 0, 0, 0); }
static void ap_hyb_store_bridge(void *a, const SiftTidBridge *br, SiftHybridSink s, void *sa, SiftHybridStats *st) { (void) ap_s1_call(239, SIFT_U64_PTR(a), SIFT_U64_PTR(br), SIFT_U64_PTR(s), SIFT_U64_PTR(sa), SIFT_U64_PTR(st), 0, 1, 0); }
static void ap_hyb_vis_batch(void *a, const SiftHybridBatch *b, uint64 *l) { (void) ap_s1_call(241, SIFT_U64_PTR(a), SIFT_U64_PTR(b), SIFT_U64_PTR(l), 0, 0, 0, 0, 0); }
static bool ap_hyb_heap_chk(void *a, SiftKey k, bool q) { return ap_s1_call(237, SIFT_U64_PTR(a), k, 0, 0, 0, 0, q, 0) != 0; }
static bool ap_hyb_ver_a(void *a, ItemPointer t, bool w, text **d) { return ap_s1_call(238, SIFT_U64_PTR(a), SIFT_U64_PTR(t), SIFT_U64_PTR(d), 0, 0, 0, 0, w) != 0; }
static bool ap_hyb_ver_b(void *a, ItemPointer t, bool w, text **d) { return ap_s1_call(238, SIFT_U64_PTR(a), SIFT_U64_PTR(t), SIFT_U64_PTR(d), 0, 0, 0, 1, w) != 0; }
static bool ap_hyb_ver_pt(void *a, ItemPointer t, bool w, text **d) { return ap_s1_call(238, SIFT_U64_PTR(a), SIFT_U64_PTR(t), SIFT_U64_PTR(d), 0, 0, 0, 2, w) != 0; }
static bool ap_hyb_ver_rest(void *a, ItemPointer t, bool w, text **d) { return ap_s1_call(238, SIFT_U64_PTR(a), SIFT_U64_PTR(t), SIFT_U64_PTR(d), 0, 0, 0, 3, w) != 0; }
static bool ap_hyb_next_cand(void *a, SiftKey *k, float4 *s) { return ap_s1_call(240, SIFT_U64_PTR(a), SIFT_U64_PTR(k), SIFT_U64_PTR(s), 0, 0, 0, 0, 0) != 0; }
static bool ap_hyb_next_hit(void *a, SiftKey *k, float4 *s) { return ap_s1_call(240, SIFT_U64_PTR(a), SIFT_U64_PTR(k), SIFT_U64_PTR(s), 0, 0, 0, 1, 0) != 0; }
static bool ap_hyb_match_pages(void *a, BlockNumber *b, uint64 *m) { return ap_s1_call(257, SIFT_U64_PTR(a), SIFT_U64_PTR(b), SIFT_U64_PTR(m), 0, 0, 0, 1, 0) != 0; }
static void ap_hyb_row_sink(void *a, const SiftHybridBatch *b) { (void) ap_s1_call(256, SIFT_U64_PTR(a), SIFT_U64_PTR(b), 0, 0, 0, 0, 0, 0); }
static void ap_hyb_or_scan(void *a, const SiftHybridBatch *b) { (void) ap_s1_call(256, SIFT_U64_PTR(a), SIFT_U64_PTR(b), 0, 0, 0, 0, 1, 0); }
static void ap_hyb_fold_sink(void *a, const SiftHybridBatch *b) { (void) ap_s1_call(267, SIFT_U64_PTR(a), SIFT_U64_PTR(b), 0, 0, 0, 0, 0, 0); }
static void ap_hyb_or_agg(void *a, const SiftHybridBatch *b) { (void) ap_s1_call(267, SIFT_U64_PTR(a), SIFT_U64_PTR(b), 0, 0, 0, 0, 1, 0); }
static bool ap_hyb_agg_recheck(void *a, uint64 k) { return ap_hyb_heap_chk(a, k, true); }
static bool ap_hyb_vetted_later(void *a pg_attribute_unused(), SiftKey k pg_attribute_unused(), bool q pg_attribute_unused()) { return true; }
static bool ap_hyb_par_sb(void *a, uint32 *lo, uint32 *hi) { return ap_s1_call(266, SIFT_U64_PTR(a), SIFT_U64_PTR(lo), SIFT_U64_PTR(hi), 0, 0, 0, 1, 0) != 0; }
static bool ap_hyb_par_hit(void *a, SiftKey *k, float4 *s) { return ap_s1_call(266, SIFT_U64_PTR(a), SIFT_U64_PTR(k), SIFT_U64_PTR(s), 0, 0, 0, 2, 0) != 0; }
static void ap_hyb_par_morsel(void *l, const SiftMorsel *m, SiftAggParWorkerStats *s pg_attribute_unused()) { (void) ap_s1_call(266, SIFT_U64_PTR(ap_cur_par_shell), SIFT_U64_PTR(sift_agg_par_local_group(l)), m->first, m->n, 0, 0, 0, 0); }
static bool ap_hyb_iter_page(void *a, BlockNumber *blk, uint64 *m) { return ap_s1_call(266, SIFT_U64_PTR(a), SIFT_U64_PTR(blk), SIFT_U64_PTR(m), 0, 0, 0, 3, 0) != 0; }

static Plan *ap_hyb_plan_path(PlannerInfo *r, RelOptInfo *rel, CustomPath *b, List *tl, List *cl, List *cp pg_attribute_unused()) { return AP_U2P(ap_s1_call(212, SIFT_U64_PTR(r), SIFT_U64_PTR(rel), SIFT_U64_PTR(b), SIFT_U64_PTR(tl), SIFT_U64_PTR(cl), 0, 0, 0)); }
static Plan *ap_hyb_agg_plan_path(PlannerInfo *r, RelOptInfo *rel pg_attribute_unused(), CustomPath *b, List *tl, List *cl pg_attribute_unused(), List *cp pg_attribute_unused()) { return AP_U2P(ap_s1_call(213, SIFT_U64_PTR(r), SIFT_U64_PTR(b), SIFT_U64_PTR(tl), 0, 0, 0, 0, 0)); }
static const CustomPathMethods ap_hyb_path_methods = {"Sift Hybrid Scan", ap_hyb_plan_path, NULL};
static const CustomPathMethods ap_hyb_agg_path_methods = {"Sift Hybrid Aggregate", ap_hyb_agg_plan_path, NULL};

static bool ap_hyb_recheck(ScanState *ss pg_attribute_unused(), TupleTableSlot *s pg_attribute_unused()) { return true; }

#define AP_HYB_EXEC_FNS(pfx, b) \
	static TupleTableSlot *pfx##_next(ScanState *ss) { return AP_U2P(ap_s1_call((b) + 1, SIFT_U64_PTR(ss), SIFT_U64_PTR(ss->ss_ScanTupleSlot), 0, 0, 0, 0, 0, 0)); } \
	static void pfx##_begin(CustomScanState *n, EState *e, int f pg_attribute_unused()) { (void) ap_s1_call((b), SIFT_U64_PTR(n), SIFT_U64_PTR(e), 0, 0, 0, 0, 0, 0); } \
	static void pfx##_rescan(CustomScanState *n) { (void) ap_s1_call((b) + 2, SIFT_U64_PTR(n), 0, 0, 0, 0, 0, 0, 0); } \
	static void pfx##_end(CustomScanState *n) { (void) ap_s1_call((b) + 3, SIFT_U64_PTR(n), 0, 0, 0, 0, 0, 0, 0); } \
	static void pfx##_explain(CustomScanState *n, List *a, ExplainState *e) { (void) ap_s1_call((b) + 4, SIFT_U64_PTR(n), SIFT_U64_PTR(a), SIFT_U64_PTR(e), 0, 0, 0, 0, 0); } \
	static Size pfx##_est(CustomScanState *n, ParallelContext *p) { return (Size) ap_s1_call((b) + 5, SIFT_U64_PTR(n), SIFT_U64_PTR(p), 0, 0, 0, 0, 0, 0); } \
	static void pfx##_init_dsm(CustomScanState *n, ParallelContext *p, void *c) { (void) ap_s1_call((b) + 5, SIFT_U64_PTR(n), SIFT_U64_PTR(p), SIFT_U64_PTR(c), 0, 0, 0, 1, 0); } \
	static void pfx##_reinit_dsm(CustomScanState *n, ParallelContext *p, void *c) { (void) ap_s1_call((b) + 5, SIFT_U64_PTR(n), SIFT_U64_PTR(p), SIFT_U64_PTR(c), 0, 0, 0, 2, 0); } \
	static void pfx##_worker(CustomScanState *n, shm_toc *t pg_attribute_unused(), void *c) { (void) ap_s1_call((b) + 5, SIFT_U64_PTR(n), 0, SIFT_U64_PTR(c), 0, 0, 0, 3, 0); }

AP_HYB_EXEC_FNS(ap_hyb_scan, 250)
AP_HYB_EXEC_FNS(ap_hyb_agg, 260)
static TupleTableSlot *ap_hyb_scan_exec(CustomScanState *n) { return ExecScan(&n->ss, ap_hyb_scan_next, ap_hyb_recheck); }
static void ap_hyb_agg_shut(CustomScanState *n) { (void) ap_s1_call(265, SIFT_U64_PTR(n), 0, 0, 0, 0, 0, 4, 0); }

static TupleTableSlot *
ap_hyb_agg_exec(CustomScanState *n)
{
	MemoryContext old = CurrentMemoryContext;
	TupleTableSlot *s = ExecScan(&n->ss, ap_hyb_agg_next, ap_hyb_recheck);

	MemoryContextSwitchTo(old);
	return s;
}

static const CustomExecMethods ap_hyb_exec_m = {.CustomName = "Sift Hybrid Scan", .BeginCustomScan = ap_hyb_scan_begin, .ExecCustomScan = ap_hyb_scan_exec, .EndCustomScan = ap_hyb_scan_end, .ReScanCustomScan = ap_hyb_scan_rescan, .ExplainCustomScan = ap_hyb_scan_explain, .EstimateDSMCustomScan = ap_hyb_scan_est, .InitializeDSMCustomScan = ap_hyb_scan_init_dsm, .ReInitializeDSMCustomScan = ap_hyb_scan_reinit_dsm, .InitializeWorkerCustomScan = ap_hyb_scan_worker};
static const CustomExecMethods ap_hyb_agg_exec_m = {.CustomName = "Sift Hybrid Aggregate", .BeginCustomScan = ap_hyb_agg_begin, .ExecCustomScan = ap_hyb_agg_exec, .EndCustomScan = ap_hyb_agg_end, .ReScanCustomScan = ap_hyb_agg_rescan, .ExplainCustomScan = ap_hyb_agg_explain, .EstimateDSMCustomScan = ap_hyb_agg_est, .InitializeDSMCustomScan = ap_hyb_agg_init_dsm, .ReInitializeDSMCustomScan = ap_hyb_agg_reinit_dsm, .InitializeWorkerCustomScan = ap_hyb_agg_worker, .ShutdownCustomScan = ap_hyb_agg_shut};
SIFT_CSCAN_CREATE_STATE(ap_hyb_create, ApHybShell, ap_hyb_exec_m, NULL)
SIFT_CSCAN_CREATE_STATE(ap_hyb_agg_create, ApHybShell, ap_hyb_agg_exec_m, NULL)
const CustomScanMethods sift_hybrid_plan_methods = {"Sift Hybrid Scan", ap_hyb_create};
const CustomScanMethods sift_hybrid_agg_plan_methods = {"Sift Hybrid Aggregate", ap_hyb_agg_create};

void *
sift_ap_s1_cb(uint32 idx)
{
	static void *const tbl[] = {
		(void *) &ap_hyb_path_methods, (void *) &ap_hyb_agg_path_methods, (void *) &sift_hybrid_plan_methods, (void *) &sift_hybrid_agg_plan_methods, ap_s1_star_emit_nulls,
		ap_hyb_ver_a, ap_hyb_ver_b, ap_hyb_ver_pt, ap_hyb_ver_rest, sift_par_next_range, ap_hyb_par_sb, ap_hyb_vetted_later, ap_hyb_heap_chk, ap_hyb_vis_batch, ap_hyb_next_hit,
		ap_hyb_next_cand, ap_hyb_match_pages, ap_hyb_row_sink, ap_hyb_par_hit, ap_hyb_fold_sink, ap_hyb_iter_page, ap_hyb_agg_recheck, ap_hyb_or_agg, ap_hyb_or_scan, ap_hyb_store_quals, ap_hyb_store_bridge, ap_hyb_index_text, ap_hyb_par_morsel
	};

	return idx < lengthof(tbl) ? tbl[idx] : NULL;
}

PlannedStmt *
sift_hybrid_plan_base(SIFT_PLANNER_PARAMS)
{
	SIFT_PLAN_COUNT(plan_passes);
	return ap_prev_hyb_planner_hook ? ap_prev_hyb_planner_hook(SIFT_PLANNER_ARGS(parse)) : standard_planner(SIFT_PLANNER_ARGS(parse));
}

static PlannedStmt *
ap_semi_planner(SIFT_PLANNER_PARAMS)
{
	S1Io		io = {.a = {SIFT_U64_PTR(parse), SIFT_U64_PTR(boundParams)}};
	Query	   *alt;
	PlannedStmt *std, *hyb;
	bool		outer;

	sift_ap_s1_call(214, &io);
	alt = AP_U2P(io.out[0]);
	std = io.out[1] ? NULL : sift_hybrid_plan_base(SIFT_PLANNER_ARGS(parse));
	if (!alt)
		return std;
	outer = ap_semi_planning;
	ap_semi_planning = true;
	PG_TRY();
	{
		hyb = sift_hybrid_plan_base(SIFT_PLANNER_ARGS(alt));
	}
	PG_FINALLY();
	{
		ap_semi_planning = outer;
	}
	PG_END_TRY();
	return ap_s1_call(215, SIFT_U64_PTR(hyb->planTree), SIFT_U64_PTR(std ? std->planTree : NULL), 0, 0, 0, 0, 0, 0) ? hyb : (std ? std : sift_hybrid_plan_base(SIFT_PLANNER_ARGS(parse)));
}

static void
ap_hyb_pathlist_hook(PlannerInfo *r, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	if (ap_prev_hyb_pathlist_hook)
		ap_prev_hyb_pathlist_hook(r, rel, rti, rte);
	sift_ap_hyb_pathlist(r, rel, rti, rte);
}

static void
ap_hyb_upper_hook(PlannerInfo *r, UpperRelationKind s, RelOptInfo *in, RelOptInfo *out, void *ex)
{
	if (ap_prev_hyb_upper_hook)
		ap_prev_hyb_upper_hook(r, s, in, out, ex);
	sift_ap_hyb_upper_paths(r, s, in, out, ex);
}

void
sift_hybrid_init(void)
{
	RegisterCustomScanMethods(&sift_hybrid_plan_methods);
	RegisterCustomScanMethods(&sift_hybrid_agg_plan_methods);
	ap_prev_hyb_planner_hook = planner_hook;
	planner_hook = ap_semi_planner;
	ap_prev_hyb_pathlist_hook = set_rel_pathlist_hook;
	set_rel_pathlist_hook = ap_hyb_pathlist_hook;
	ap_prev_hyb_upper_hook = create_upper_paths_hook;
	create_upper_paths_hook = ap_hyb_upper_hook;
}

static FunctionCallInfo
ap_gen_init_fn(Oid fn, Expr *e, FmgrInfo *fi, int nargs, Oid coll, AggState *as)
{
	FunctionCallInfo fc = palloc0(SizeForFunctionCallInfo(nargs));

	fmgr_info(fn, fi);
	if (e)
		fmgr_info_set_expr((Node *) e, fi);
	InitFunctionCallInfoData(*fc, fi, nargs, coll, (Node *) as, NULL);
	return fc;
}

static Datum
ap_gen_invoke(AggGen *gen, AggGenAgg *ga, FunctionCallInfo fc, bool is_final, bool switch_tmp, bool *isnull)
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
ap_e_s1_gen(SiftApArgs *a)
{
	uint64		sub = a->u[0];
	AggGen	   *gen = (AggGen *) a->p[0];
	AggGenAgg  *ga = (AggGenAgg *) a->p[1];

	if (sub == 0)
	{
		HeapTuple	tup = SearchSysCache1(AGGFNOID, ObjectIdGetDatum((Oid) a->u[1]));
		HeapTuple	proc = SearchSysCache1(PROCOID, ObjectIdGetDatum((Oid) a->u[1]));
		Form_pg_aggregate ag;
		bool		inull = true;
		Datum		txt;

		SIFT_INVARIANT(HeapTupleIsValid(tup) && HeapTupleIsValid(proc), "cache lookup failed for aggregate %u", (Oid) a->u[1]);
		ag = (Form_pg_aggregate) GETSTRUCT(tup);
		txt = SysCacheGetAttr(AGGFNOID, tup, Anum_pg_aggregate_agginitval, &inull);
		if (!inull)
			txt = PointerGetDatum(DatumGetTextPCopy(txt));
		*a = (SiftApArgs) {.u = {ag->aggtransfn, ag->aggfinalfn, ag->aggcombinefn, ag->aggserialfn, ag->aggdeserialfn, ag->aggtranstype, ag->aggfinalextra, ((Form_pg_proc) GETSTRUCT(proc))->proowner}, .i = {(int64) txt, inull}};
		ReleaseSysCache(proc);
		ReleaseSysCache(tup);
	}
	else if (sub == 7)
		a->p[0] = ap_gen_init_fn((Oid) a->u[1], (Expr *) a->p[0], (FmgrInfo *) a->p[1], (int) a->i[0], (Oid) a->u[2], (AggState *) a->p[2]);
	else if (sub == 8)
	{
		bool		nl = false;

		a->u[0] = (uint64) ap_gen_invoke(gen, ga, (FunctionCallInfo) a->p[2], a->u[1] != 0, a->u[2] != 0, &nl);
		a->u[1] = nl;
	}
	else if (sub == 9)
	{
		bool		rw = DatumIsReadWriteExpandedObject((Datum) a->u[1], false, (int16) a->i[0]);

		a->u[0] = rw && MemoryContextGetParent(DatumGetEOHP((Datum) a->u[1])->eoh_context) == (MemoryContext) a->p[0];
		a->u[1] = rw;
	}
	else if (sub == 2)
	{
		AggAcc	   *acc = (AggAcc *) a->p[2];
		bool		an = (acc->n & AGGGEN_NULL) != 0;

		ga->ffc->args[0].value = MakeExpandedObjectReadOnly((Datum) acc->v0, an, ga->tlen);
		ga->ffc->args[0].isnull = an;
		*a = (SiftApArgs) {.u = {(uint64) ga->nfinal | ((uint64) ga->ndirect << 16) | ((uint64) ga->finalfn.fn_strict << 32), an, 1}};
	}
	else if (sub == 5)
	{
		SiftAggGroup *g = (SiftAggGroup *) a->p[0];

		if (a->i[0] == 0)
			*a = (SiftApArgs) {.p = {&g->set[a->u[1]].plain[a->u[2]]}, .u = {(uint64) g->set[a->u[1]].nk | ((uint64) g->set[a->u[1]].plain_row << 32), g->set[a->u[1]].ht.capacity, g->off[a->u[2]]}};
		else
		{
			uint32		nx = sift_ht_next_occupied(&g->set[a->u[1]].ht, (uint32) a->u[2]);

			*a = nx < g->set[a->u[1]].ht.capacity ? (SiftApArgs) {.p = {sift_ht_ext(&g->set[a->u[1]].ht, &g->set[a->u[1]].ht.slots[nx]) + a->u[3]}, .u = {1, nx}} : (SiftApArgs) {0};
		}
	}
}

static void
ap_e_s1_exec(SiftApArgs *a)
{
	uint64		sub = a->u[0];
	void	   *p0 = a->p[0], *p1 = a->p[1], *p2 = a->p[2], *p3 = a->p[3];

	if (sub == 1)
	{
		if (a->i[0] == 11)
		{
			SiftBatchSel heads;

			sift_agg_step_runs((SiftAggStep *) p0, (const SiftVec *) p1, (const SiftBatchSel *) p2, &heads, (uint16 *) a->p[4]);
			memcpy(p3, heads.mask, sizeof(heads.mask));
			a->u[0] = heads.n_active;
		}
		else
			a->p[0] = (void *) ((SiftAggBqCol) p0)(p1, &(SiftAggInCol) {.attno = (int) a->u[1], .typid = (Oid) a->u[2], .scale = (int) a->i[1]});
	}
	else if (sub == 3)
	{
		SiftStarLazy *lz = (SiftStarLazy *) p0;

		if (a->i[0] == 7)
			a->u[0] = ItemPointerIsValid((ItemPointerData *) p1) && table_tuple_fetch_row_version(lz->heap, (ItemPointerData *) p1, lz->snapshot, lz->slot);
		else if (a->i[0] == 10)
			a->i[0] = ApplySortComparator((Datum) a->u[1], a->u[2] != 0, (Datum) a->u[3], a->u[4] != 0, &lz->tb_ssup[a->u[5]]);
		else if (a->i[1] == 1)
			a->u[0] = table_scan_getnextslot((TableScanDesc) p0, ForwardScanDirection, (TupleTableSlot *) p1);
		else
		{
			table_endscan((TableScanDesc) p1);
			a->p[0] = ((SiftAggFirstRow *) p0)->qual;
		}
	}
	else if (sub == 4)
	{
		ApHybShell *sh = (ApHybShell *) p0;
		int64		k = a->i[0];

		if (k == 99)
			*a = (SiftApArgs) {.p = {&sh->rs, &sh->rs_owned, &sh->iinfo, &sh->heapslot, &sh->tsch, &sh->owner, &sh->shape, &sh->eng}, .u = {SIFT_U64_PTR(&sh->store), SIFT_U64_PTR(&sh->fstats), SIFT_U64_PTR(&sh->par), SIFT_U64_PTR(&sh->vmbuf), SIFT_U64_PTR(&sh->matches), SIFT_SB_PAGES}};
		else if (k == 0)
		{
			CustomScan *cs = (CustomScan *) sh->css.ss.ps.plan;
			TupleTableSlot *sl = sh->css.ss.ss_ScanTupleSlot;
			uint64		p[24] = {SIFT_U64_PTR(sh->rs), SIFT_U64_PTR(cs), SIFT_U64_PTR(sh->css.ss.ss_currentRelation), SIFT_U64_PTR(sh->css.ss.ps.state), SIFT_U64_PTR(cs->custom_private), SIFT_U64_PTR(cs->custom_exprs), SIFT_U64_PTR(cs->custom_scan_tlist), SIFT_U64_PTR(sh->css.ss.ps.state->es_query_cxt), SIFT_U64_PTR(&sh->vis), SIFT_U64_PTR(&sh->par), SIFT_U64_PTR(&sh->matches), SIFT_U64_PTR(&sh->pm), SIFT_U64_PTR(&sh->stats), SIFT_U64_PTR(&sh->out_tid), SIFT_U64_PTR(sl), SIFT_U64_PTR(sl->tts_values), SIFT_U64_PTR(sl->tts_isnull), (uint64) sl->tts_tupleDescriptor->natts, SIFT_U64_PTR(sh->css.ss.ps.ps_ExprContext->ecxt_per_tuple_memory), (uint64) (int64) work_mem, SIFT_U64_PTR(&sh->a_stats), SIFT_U64_PTR(&sh->vmbuf), SIFT_U64_PTR(sh->css.ss.ps.state->es_snapshot), (uint64) cs->scan.scanrelid | ((uint64) cs->scan.plan.parallel_aware << 32)};

			memcpy(p1, p, sizeof(p));
			a->p[0] = sh->rs;
		}
		else if (k == 8)
		{
			SiftArrQuery *aq = MemoryContextAllocZero((MemoryContext) p1, sizeof(SiftArrQuery));

			sift_phase_visit(sift_resource_id(agg_hybrid_arrays, eval_array_visits, count));
			aq->kind = (SiftArrKind) a->u[3];
			*a = (SiftApArgs) {.p = {array_create_iterator(DatumGetArrayTypeP((Datum) a->u[2]), 0, NULL), aq}};
		}
		else if (k == 9 && a->u[1] == 2)
		{
			dsa_area   *dsa = sh->css.ss.ps.state->es_query_dsa;
			dsa_pointer dp;

			if ((Size) a->u[3] > sh->shape.shared_bytes)
				ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("hybrid directory exceeds the reserved parallel layout"),
						 errhint("Set max_parallel_workers_per_gather = 0 for this query.")));
			dp = dsa ? dsa_allocate_extended(dsa, (Size) a->u[3], DSA_ALLOC_NO_OOM) : InvalidDsaPointer;
			if (DsaPointerIsValid(dp))
			{
				memcpy(dsa_get_address(dsa, dp), p1, (Size) a->u[3]);
				a->p[0] = dsa_get_address(dsa, dp);
			}
			a->u[0] = (uint64) dp;
		}
		else if (k == 9 && a->u[1] == 3)
		{
			MemoryContext old = MemoryContextSwitchTo((MemoryContext) a->p[4]);
			ApHybShell *prev = ap_cur_par_shell;
			bool		got = false;

			ap_cur_par_shell = sh;
			PG_TRY();
			{
				got = sift_agg_par_next((SiftAggParRun *) p3, ((TupleTableSlot *) p2)->tts_values, ((TupleTableSlot *) p2)->tts_isnull);
			}
			PG_CATCH();
			{
				ap_cur_par_shell = prev;
				MemoryContextSwitchTo(old);
				PG_RE_THROW();
			}
			PG_END_TRY();
			ap_cur_par_shell = prev;
			MemoryContextSwitchTo(old);
			a->p[0] = p3;
			a->u[0] = got;
		}
		else if (k == 10 && a->u[1] == 8)
			a->u[0] = IsMVCCSnapshot(sh->css.ss.ps.state->es_snapshot) && VM_ALL_VISIBLE((Relation) p1, (BlockNumber) a->u[4], &sh->vmbuf);
	}
}

/* op 409: Irreducible PlanBridge Exec/Window/Marker leaves */
typedef struct ApWinRunFeed
{
	SiftAggSource *src;
	const SiftAggWindowSpec *spec;
	SiftWinCarry *carry;
	SiftAggBatch b;
} ApWinRunFeed;

struct SiftAggWindowRun
{
	SiftWindowExec *w;
	ApWinRunFeed fd;
};

static bool
ap_win_feed_next(void *p, SiftWinBatch *o)
{
	ApWinRunFeed *fd = p;
	const SiftAggWindowSpec *s = fd->spec;

	if (!fd->src->next(fd->src, &fd->b))
		return false;
	if (fd->carry)
		sift_win_carry_put(fd->carry, &fd->b);
	o->n = fd->b.n;
	o->tag = fd->b.tag;
	o->mask = fd->b.mask;
	for (int i = 0; i < s->win.n_part; i++)
		o->part[i] = &fd->b.col[s->part_slot[i]];
	for (int i = 0; i < s->win.n_ord; i++)
		o->ord[i] = &fd->b.col[s->ord_slot[i]];
	for (int f = 0; f < s->win.n_funcs; f++)
	{
		o->arg[f] = s->arg_slot[f] >= 0 ? &fd->b.col[s->arg_slot[f]] : NULL;
		o->arg2[f] = s->arg2_slot[f] >= 0 ? &fd->b.col[s->arg2_slot[f]] : NULL;
	}
	return true;
}

static void ap_win_feed_skip(void *p, const int64 *k, const bool *n) { ((ApWinRunFeed *) p)->src->skip(((ApWinRunFeed *) p)->src, k, n); }

static void
ap_e_pb_exec(SiftApArgs *a)
{
	uint64		sub = a->u[0];
	uint64		k = a->u[1];

	if (sub == 0)
	{
		if (k == 98)
		{
			Jsonb	   *jb = memcpy(palloc((uint32) a->u[4]), a->p[0], (uint32) a->u[4]);
			JsonbValue	jv;

			if (!JsonbExtractScalar(&jb->root, &jv))
				*a = (SiftApArgs) {.p = {a->u[2] ? JsonbToCString(NULL, &jb->root, (int) a->u[4]) : NULL}, .u = {0}};
			else
				*a = (SiftApArgs) {.p = {jv.type == jbvString ? jv.val.string.val : jv.type == jbvNumeric ? (void *) jv.val.numeric : NULL}, .u = {1, (uint64) jv.type, jv.type == jbvString ? (uint64) jv.val.string.len : jv.type == jbvBool ? (uint64) jv.val.boolean : 0}};
		}
		else if (k == 97)
		{
			ErrorSaveContext esc = {.type = T_ErrorSaveContext};
			Datum		val = 0;

			a->u[0] = DirectInputFunctionCallSafe((PGFunction) a->p[0], (char *) a->p[1], InvalidOid, -1, (Node *) &esc, &val);
			a->u[1] = (uint64) val;
		}
		else if (k == 7)
			a->p[0] = zone_open(a->p[0], session_timezone);
		return;
	}
	if (k == 4)
	{
		SiftAggWindowRun *r = MemoryContextAllocAligned(a->p[0], sizeof(*r), _Alignof(SiftAggWindowRun), MCXT_ALLOC_ZERO);

		r->fd = (ApWinRunFeed) {.src = a->p[2], .spec = a->p[1], .carry = a->p[3]};
		r->w = sift_window_create(a->p[0], &((const SiftAggWindowSpec *) a->p[1])->win, (uint64) work_mem * 1024 / 4, ap_win_feed_next, ((SiftAggSource *) a->p[2])->skip ? ap_win_feed_skip : NULL, &r->fd, (SiftWinEmit) a->p[4], a->p[5]);
		a->p[0] = r;
	}
	else if (k == 6)
	{
		if (a->u[2] != SDB_OK)
			ereport(ERROR, (errcode(a->u[2] == SDB_STRIDE_MONTHS ? ERRCODE_FEATURE_NOT_SUPPORTED : ERRCODE_DATETIME_VALUE_OUT_OF_RANGE), errmsg("%s", sift_datebin_message((SiftDateBinStatus) a->u[2]))));
	}
	else
		ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("bigint out of range")));
}

void
sift_ap_e_op(uint32 op, SiftApArgs *a)
{
	if (op == 400)
		ap_e_recfn(a);
	else if (op <= 403)
		ap_e_unnest_exec(op, a);
	else if (op == 404)
		ap_e_pg_exec(a);
	else if (op == 405)
		ap_e_scope_exec(a);
	else if (op == 406)
		ap_e_join_exec(a);
	else if (op == 407)
		ap_e_s1_gen(a);
	else if (op == 408)
		ap_e_s1_exec(a);
	else if (op == 409)
		ap_e_pb_exec(a);
}

static inline uint64
ap_cut_u64(SiftCut c)
{
	return (uint64) (uint32) c.kind | ((uint64) (uint32) c.n << 32);
}

#define AP_P(i) ((void *) (uintptr_t) a[(i)])
#define AP_V0(expr) ((expr), (uint64) 0)

uint64
sift_ap_try_fn_e(uint32 sig, void *fn, const uint64 *a, uint64 *out)
{
	(void) out;
	switch (sig)
	{
		case 300: return SIFT_U64_PTR(((void *(*) (void *, void *, void *, void *, int, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), (int) a[4], AP_P(5)));
		case 301: return SIFT_U64_PTR(((void *(*) (void *, void *, void *, int, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), (int) a[3], AP_P(4)));
		case 302: return SIFT_U64_PTR(((void *(*) (void *, uint32, int, void *)) fn)(AP_P(0), (uint32) a[1], (int) a[2], AP_P(3)));
		case 303: return ((bool (*) (void *, uint32, int, void *)) fn)(AP_P(0), (uint32) a[1], (int) a[2], AP_P(3));
		case 304: return ((bool (*) (void *, void *, void *, void *, void *, bool, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), AP_P(4), a[5] != 0, AP_P(6));
		case 305: return AP_V0(((void (*) (void *, int16, void *, uint32, int32, int)) fn)(AP_P(0), (int16) a[1], AP_P(2), (uint32) a[3], (int32) a[4], (int) a[5]));
		case 306: return AP_V0(((void (*) (void *, int16, uint32)) fn)(AP_P(0), (int16) a[1], (uint32) a[2]));
		case 307: return ((bool (*) (void *, bool, bool, void *)) fn)(AP_P(0), a[1] != 0, a[2] != 0, AP_P(3));
		case 309: return AP_V0(((void (*) (void *, void *, int)) fn)(AP_P(0), AP_P(1), (int) a[2]));
		case 311: return SIFT_U64_PTR(((void *(*) (int)) fn)((int) a[0]));
		case 312: return AP_V0(((void (*) (void *, int, void *, bool, void *)) fn)(AP_P(0), (int) a[1], AP_P(2), a[3] != 0, AP_P(4)));
		case 314: return AP_V0(((void (*) (void *, int16, uint16, uint32, uint64)) fn)(AP_P(0), (int16) a[1], (uint16) a[2], (uint32) a[3], a[4]));
		case 315: return SIFT_U64_PTR(((void *(*) (void *, void *, void *, int)) fn)(AP_P(0), AP_P(1), AP_P(2), (int) a[3]));
		case 316: return AP_V0(((void (*) (void *, void *, int, void *, int)) fn)(AP_P(0), AP_P(1), (int) a[2], AP_P(3), (int) a[4]));
		case 318: return SIFT_U64_PTR(((void *(*) (void *, void *, void *, void *, void *, void *, int, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), AP_P(4), AP_P(5), (int) a[6], AP_P(7)));
		case 319: return ((uint32 (*) (void *, int, void *, void *)) fn)(AP_P(0), (int) a[1], AP_P(2), AP_P(3));
		case 320: return AP_V0(((void (*) (void *, void *, void *, void *, int, void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), (int) a[4], AP_P(5), AP_P(6), AP_P(7), AP_P(8)));
		case 321: return SIFT_U64_PTR(((void *(*) (void *, void *, int, void *, void *, int, void *)) fn)(AP_P(0), AP_P(1), (int) a[2], AP_P(3), AP_P(4), (int) a[5], AP_P(6)));
		case 322: return ((bool (*) (uint32, uint32, int, void *, int, void *)) fn)((uint32) a[0], (uint32) a[1], (int) a[2], AP_P(3), (int) a[4], AP_P(5));
		case 323: return ((bool (*) (uint32, int, void *, int, void *)) fn)((uint32) a[0], (int) a[1], AP_P(2), (int) a[3], AP_P(4));
		case 324: return ((bool (*) (void *, void *, void *, void *, int16, int16, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), (int16) a[4], (int16) a[5], AP_P(6), AP_P(7), AP_P(8));
		case 325: return ((bool (*) (uint32, uint32, int, int64, void *, int)) fn)((uint32) a[0], (uint32) a[1], (int) a[2], (int64) a[3], AP_P(4), (int) a[5]);
		case 326: return ((bool (*) (uint32, uint32, int, void *, int, int64, int)) fn)((uint32) a[0], (uint32) a[1], (int) a[2], AP_P(3), (int) a[4], (int64) a[5], (int) a[6]);
		case 327: return ((bool (*) (uint32, uint32, int, void *, int, void *, void *, void *)) fn)((uint32) a[0], (uint32) a[1], (int) a[2], AP_P(3), (int) a[4], AP_P(5), AP_P(6), AP_P(7));
		case 328: return AP_V0(((void (*) (void *, void *, void *, void *, void *, void *, int, void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), AP_P(4), AP_P(5), (int) a[6], AP_P(7), AP_P(8), AP_P(9), AP_P(10)));
		case 329: return AP_V0(((void (*) (void *, void *, void *, void *, void *, int, void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), AP_P(4), (int) a[5], AP_P(6), AP_P(7), AP_P(8), AP_P(9)));
		case 330: return AP_V0(((void (*) (void *, void *, int, void *, uint32, void *, int, uint32, void *, int, void *, bool, void *, void *)) fn)(AP_P(0), AP_P(1), (int) a[2], AP_P(3), (uint32) a[4], AP_P(5), (int) a[6], (uint32) a[7], AP_P(8), (int) a[9], AP_P(10), a[11] != 0, AP_P(12), AP_P(13)));
		case 331: return SIFT_U64_PTR(((void *(*) (void *, int, void *, void *, void *, void *, int, void *, int)) fn)(AP_P(0), (int) a[1], AP_P(2), AP_P(3), AP_P(4), AP_P(5), (int) a[6], AP_P(7), (int) a[8]));
		case 332: return ((bool (*) (void *, bool, bool, void *, void *)) fn)(AP_P(0), a[1] != 0, a[2] != 0, AP_P(3), AP_P(4));
		case 334: return AP_V0(((void (*) (void *, void *, int64, void *)) fn)(AP_P(0), AP_P(1), (int64) a[2], AP_P(3)));
		case 335: return AP_V0(((void (*) (void *, void *, uint64, void *)) fn)(AP_P(0), AP_P(1), a[2], AP_P(3)));
		case 336: return (uint64) (int64) ((int (*) (void *, void *, int16, uint32, int16, void *)) fn)(AP_P(0), AP_P(1), (int16) a[2], (uint32) a[3], (int16) a[4], AP_P(5));
		case 338: return AP_V0(((void (*) (void *, void *, void *, void *, void *, int, void *, void *, int, void *, void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), AP_P(4), (int) a[5], AP_P(6), AP_P(7), (int) a[8], AP_P(9), AP_P(10), AP_P(11), AP_P(12), AP_P(13)));
		case 339: return AP_V0(((void (*) (void *, int, uint64)) fn)(AP_P(0), (int) a[1], a[2]));
		case 340: return SIFT_U64_PTR(((void *(*) (bool)) fn)(a[0] != 0));
		case 341: return (uint64) (int64) ((int (*) (void *, int, off_t, int)) fn)(AP_P(0), (int) a[1], (off_t) a[2], (int) a[3]);
		case 342: return AP_V0(((void (*) (void *, void *, size_t)) fn)(AP_P(0), AP_P(1), (size_t) a[2]));
		case 343: return AP_V0(((void (*) (uint32, void *, void *)) fn)((uint32) a[0], AP_P(1), AP_P(2)));
		case 344: return SIFT_U64_PTR(((void *(*) (void *, void *, int, void *, void *, void *, void *, uint64, int64, bool)) fn)(AP_P(0), AP_P(1), (int) a[2], AP_P(3), AP_P(4), AP_P(5), AP_P(6), a[7], (int64) a[8], a[9] != 0));
		case 345: return SIFT_U64_PTR(((void *(*) (void *, uint64, int64, bool, bool, void *, void *)) fn)(AP_P(0), a[1], (int64) a[2], a[3] != 0, a[4] != 0, AP_P(5), AP_P(6)));
		case 346: return AP_V0(((void (*) (void *, uint32, uint64, int64)) fn)(AP_P(0), (uint32) a[1], a[2], (int64) a[3]));
		case 347: return ((bool (*) (void *, void *, int, void *, void *, int, void *, int, void *)) fn)(AP_P(0), AP_P(1), (int) a[2], AP_P(3), AP_P(4), (int) a[5], AP_P(6), (int) a[7], AP_P(8));
		case 348: return (uint64) (int64) ((int (*) (uint32, uint64, void *, int, void *)) fn)((uint32) a[0], a[1], AP_P(2), (int) a[3], AP_P(4));
		case 352: return ((bool (*) (void *, void *, int, int64, void *)) fn)(AP_P(0), AP_P(1), (int) a[2], (int64) a[3], AP_P(4));
		case 353: return AP_V0(((void (*) (void *, void *, int, uint32)) fn)(AP_P(0), AP_P(1), (int) a[2], (uint32) a[3]));
		case 354: return AP_V0(((void (*) (void *, int, uint32)) fn)(AP_P(0), (int) a[1], (uint32) a[2]));
		case 355: return AP_V0(((void (*) (void *, void *, void *, size_t)) fn)(AP_P(0), AP_P(1), AP_P(2), (size_t) a[3]));
		case 357: return SIFT_U64_PTR(((void *(*) (void *, int64, void *, void *)) fn)(AP_P(0), (int64) a[1], AP_P(2), AP_P(3)));
		case 358: return SIFT_U64_PTR(((void *(*) (void *, uint32, void *, size_t, void *, void *)) fn)(AP_P(0), (uint32) a[1], AP_P(2), (size_t) a[3], AP_P(4), AP_P(5)));
		case 359: return AP_V0(((void (*) (void *, uint64, uint64, int64)) fn)(AP_P(0), a[1], a[2], (int64) a[3]));
		case 360: return ((uint64 (*) (void *, void *, void *, bool, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), a[3] != 0, AP_P(4), AP_P(5));
		case 361: return SIFT_U64_PTR(((void *(*) (void *, void *, void *, void *, void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), AP_P(4), AP_P(5), AP_P(6), AP_P(7)));
		case 362: return AP_V0(((void (*) (void *, void *, void *, void *, void *, void *, int, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), AP_P(4), AP_P(5), (int) a[6], AP_P(7), AP_P(8)));
		case 363: return AP_V0(((void (*) (void *, void *, uint32, int, int, size_t, int, int, double, uint64)) fn)(AP_P(0), AP_P(1), (uint32) a[2], (int) a[3], (int) a[4], (size_t) a[5], (int) a[6], (int) a[7], ap_u64_f64(a[8]), a[9]));
		case 364: return SIFT_U64_PTR(((void *(*) (bool, bool, int)) fn)(a[0] != 0, a[1] != 0, (int) a[2]));
		case 365: return AP_V0(((void (*) (void *, int16, void *, int16)) fn)(AP_P(0), (int16) a[1], AP_P(2), (int16) a[3]));
		case 366: return ((uint32 (*) (uint32, int)) fn)((uint32) a[0], (int) a[1]);
		case 367: return AP_V0(((void (*) (void *, int, int16, uint16, uint32, uint32, uint32, uint64)) fn)(AP_P(0), (int) a[1], (int16) a[2], (uint16) a[3], (uint32) a[4], (uint32) a[5], (uint32) a[6], a[7]));
		case 368: return ap_f64_u64(((double (*) (double, double, void *)) fn)(ap_u64_f64(a[0]), ap_u64_f64(a[1]), AP_P(2)));
		case 369: return SIFT_U64_PTR(((void *(*) (size_t, size_t, int)) fn)((size_t) a[0], (size_t) a[1], (int) a[2]));
		case 370: return ((uint32 (*) (void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2));
		case 371: return ap_f64_u64(((double (*) (uint32, void *)) fn)((uint32) a[0], AP_P(1)));
		case 372: return ap_f64_u64(((double (*) (uint32, bool, void *, void *)) fn)((uint32) a[0], a[1] != 0, AP_P(2), AP_P(3)));
		case 373: return AP_V0(((void (*) (void *, int64, int64)) fn)(AP_P(0), (int64) a[1], (int64) a[2]));
		case 374: return (uint64) ((int64 (*) (void *, int64)) fn)(AP_P(0), (int64) a[1]);
		case 375: return (uint64) (int64) ((int (*) (void *, void *, void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), AP_P(4), AP_P(5));
		case 376: return AP_V0(((void (*) (size_t, int, void *, void *, void *)) fn)((size_t) a[0], (int) a[1], AP_P(2), AP_P(3), AP_P(4)));
		case 377: return AP_V0(((void (*) (void *, int16, void *)) fn)(AP_P(0), (int16) a[1], AP_P(2)));
		case 378: return (uint64) (int64) ((int (*) (void *, void *, void *, int16, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), (int16) a[3], AP_P(4), AP_P(5), AP_P(6));
		case 379: return AP_V0(((void (*) (int)) fn)((int) a[0]));
		case 380: return SIFT_U64_PTR(((void *(*) (void *, size_t, int)) fn)(AP_P(0), (size_t) a[1], (int) a[2]));
		case 381: return (uint64) (int64) ((int (*) (uint32, uint32, uint32, uint32)) fn)((uint32) a[0], (uint32) a[1], (uint32) a[2], (uint32) a[3]);
		case 382: return AP_V0(((void (*) (int, int, void *)) fn)((int) a[0], (int) a[1], AP_P(2)));
		case 383: return ((uint32 (*) (uint32, uint32, void *, int)) fn)((uint32) a[0], (uint32) a[1], AP_P(2), (int) a[3]);
		case 384: return AP_V0(((void (*) (void *, int, int, bool, uint32, uint32, uint32, uint32, void *, void *)) fn)(AP_P(0), (int) a[1], (int) a[2], a[3] != 0, (uint32) a[4], (uint32) a[5], (uint32) a[6], (uint32) a[7], AP_P(8), AP_P(9)));
		case 385: return AP_V0(((void (*) (void *, int, uint32, uint32, uint32, uint32, void *)) fn)(AP_P(0), (int) a[1], (uint32) a[2], (uint32) a[3], (uint32) a[4], (uint32) a[5], AP_P(6)));
		case 386: return AP_V0(((void (*) (uint32, void *)) fn)((uint32) a[0], AP_P(1)));
		case 387: return ((uint64 (*) (uint32, void *, uint32, int32)) fn)((uint32) a[0], AP_P(1), (uint32) a[2], (int32) a[3]);
		case 388: return ((size_t (*) (uint64, bool, bool, int)) fn)(a[0], a[1] != 0, a[2] != 0, (int) a[3]);
		case 389: return AP_V0(((void (*) (uint64, bool, bool, int, void *)) fn)(a[0], a[1] != 0, a[2] != 0, (int) a[3], AP_P(4)));
		case 390: return ((uint64 (*) (void *, void *)) fn)(AP_P(0), AP_P(1));
		case 391: return ((uint32 (*) (uint32, bool, void *, uint32, void *, void *)) fn)((uint32) a[0], a[1] != 0, AP_P(2), (uint32) a[3], AP_P(4), AP_P(5));
		case 392: return ((uint64 (*) (SiftI128, int)) fn)((SiftI128) {.lo = a[0], .hi = (int64) a[1]}, (int) a[2]);
		case 393: return ((uint64 (*) (void *, uint16)) fn)(AP_P(0), (uint16) a[1]);
		case 394: return AP_V0(((void (*) (uint32, int32, uint64, void *)) fn)((uint32) a[0], (int32) a[1], a[2], AP_P(3)));
		case 395: return ((uint64 (*) (void *, int, bool, int)) fn)(AP_P(0), (int) a[1], a[2] != 0, (int) a[3]);
		case 396: return AP_V0(((void (*) (void *, uint64, bool, bool, bool, void *, void *, void *, void *)) fn)(AP_P(0), a[1], a[2] != 0, a[3] != 0, a[4] != 0, AP_P(5), AP_P(6), AP_P(7), AP_P(8)));
		case 397: return (uint64) (int64) ((int (*) (uint32, uint32, bool)) fn)((uint32) a[0], (uint32) a[1], a[2] != 0);
		case 398: return ((bool (*) (void *, void *, void *, bool, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), a[3] != 0, AP_P(4), AP_P(5), AP_P(6));
		case 399: return ((bool (*) (int, uint64)) fn)((int) a[0], a[1]);
		case 400: return (uint64) (int64) ((int (*) (int, void *)) fn)((int) a[0], AP_P(1));
		case 401: return AP_V0(((void (*) (void *, void *, void *, void *, void *, void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3), AP_P(4), AP_P(5), AP_P(6), AP_P(7), AP_P(8)));
		case 402: return SIFT_U64_PTR(((void *(*) (void *, int, void *)) fn)(AP_P(0), (int) a[1], AP_P(2)));
		case 403: return ap_f64_u64(((double (*) (void *, void *, int, int, void *)) fn)(AP_P(0), AP_P(1), (int) a[2], (int) a[3], AP_P(4)));
		case 404: return ap_cut_u64(((SiftCut (*) (void *)) fn)(AP_P(0)));
		case 405: return ((bool (*) (void *, uint8)) fn)(AP_P(0), (uint8) a[1]);
		case 406: return ((bool (*) (void *, int, int)) fn)(AP_P(0), (int) a[1], (int) a[2]);
		case 407: return (uint64) (int64) ((int16 (*) (void *, void *)) fn)(AP_P(0), AP_P(1));
		case 408: return AP_V0(((void (*) (void *, double, double)) fn)(AP_P(0), ap_u64_f64(a[1]), ap_u64_f64(a[2])));
		case 409: return ((uint32 (*) (void)) fn)();
		case 410: return (uint64) (int64) ((int (*) (void *, void *, void *, void *)) fn)(AP_P(0), AP_P(1), AP_P(2), AP_P(3));
		case 411: return AP_V0(((void (*) (void *, void *, int, void *, void *)) fn)(AP_P(0), AP_P(1), (int) a[2], AP_P(3), AP_P(4)));
		case 412: return ((bool (*) (void *, int16)) fn)(AP_P(0), (int16) a[1]);
		default: return 0;
	}
}
