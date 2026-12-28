/*
 * host_pg/agg_plan_pg_executor.c - Thin PG Executor, Slot, ScanKey, Fmgr, RecFn,
 * Hybrid, Gen, Star-Exec, Unnest-Exec, Scope-Exec, and Join-Exec leaves
 */
/* check-memory: allow-allocs executor slots and buffers follow PG query context */
#include "postgres.h"
#include "bm25/runs.h"
#include "bm25/segment/segment.h"

#include "access/visibilitymap.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_proc.h"
#include "executor/nodeIndexscan.h"
#include "optimizer/paths.h"
#include "optimizer/planner.h"

#include "agg/ffi.h"
#include "agg/gen/gen.h"
#include "agg/ext.h"
#include "agg/planning.h"
#include "agg/par/ffi.h"
#include "agg/star/ffi.h"
#include "agg/expr/pg.h"
#include "catalog/index.h"
#include "col/pg.h"
#include "core/runtime.h"
#include "core/ffi.h"
#include "core/sift.h"
#include "postgres/pg_plan.h"
#include "postgres/callbacks/plan.h"

static inline void
acc_wide_add_i256(AggAcc *a, const SiftI256 *x)
{
	acc_wide_add(a, x->l[0], x->l[1], (int64) x->l[2]);
}

static inline const SiftVec *
group_sum_narrow(const SiftVec *v)
{
	SIFT_INVARIANT(v->type != SVEC_NUM128 && v->type != SVEC_NUM256, "a numeric of 128 bits summed in 128 bits");
	return v;
}


#define AP_U2P(x) ((void *) (uintptr_t) (x))

#define sift_rs_scope_route_cx_gone ((void (*)(void *cx)) sift_vtbl_agg_plan_host_pg[401])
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

static ErrorData *
ap_record_call(SiftAggRecFn *f, Datum value, MemoryContext context, bool open_record, bool ordinal)
{
	ErrorData  *volatile caught = NULL;

	SIFT_PG_TRY_QUIET();
	{
		if (open_record)
			ap_recfn_open_body(f, (Datum) value, (MemoryContext) context, ordinal != 0);
		else
		{
			LOCAL_FCINFO(fcinfo, 1);

			InitFunctionCallInfoData(*fcinfo, &f->vfn, 1, InvalidOid, NULL, NULL);
			fcinfo->args[0] = (NullableDatum) {(Datum) value, false};
			(void) FunctionCallInvoke(fcinfo);
		}
	}
	SIFT_PG_CATCH_QUIET();
	{
		if (ERRCODE_TO_CATEGORY(geterrcode()) != ERRCODE_DATA_EXCEPTION)
			PG_RE_THROW();
		{
			MemoryContext old = MemoryContextSwitchTo((MemoryContext) context);

			caught = CopyErrorData();
			MemoryContextSwitchTo(old);
			FlushErrorState();
			if (open_record)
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
	return caught;
}
AP_PG_CALL(
	sift_ap_record_open, (void *record, uint64 value, void *context, int64 ordinal, void *error, SiftErrBuf *err),
	if (!error)
		ap_recfn_open_body(record, value, context, ordinal);
	else {
		ErrorData *caught = ap_record_call(record, value, context, true, ordinal);
		if (caught)
			*(ErrorData **) error = caught;
	})
AP_PG_CALL(sift_ap_record_check, (void *record, uint64 value, void *context, void **out, SiftErrBuf *err),
	*out=ap_record_call(record,value,context,false,false))
AP_PG_CALL(sift_ap_record_input, (void *record, void *text, int64 index, ApRecordInput *out, SiftErrBuf *err),
		   SiftAggRecFn *f = record;
		   ErrorSaveContext es = {.type = T_ErrorSaveContext, .details_wanted = true};
		   Datum value = 0;
		   bool ok = InputFunctionCallSafe(&f->vin[index], text, f->vio[index], -1, (Node *) &es, &value);
		   *out = (ApRecordInput){es.error_data, ok, value})
AP_PG_CALL(sift_ap_record_value, (void *record, uint64 value, ApRecordValue *out, SiftErrBuf *err),
		   SiftAggRecFn *f = record;
		   LOCAL_FCINFO(fcinfo, 2);
		   InitFunctionCallInfoData(*fcinfo, &f->vfn, 2, InvalidOid, NULL, NULL);
		   fcinfo->args[0] = (NullableDatum){value, false};
		   fcinfo->args[1] = (NullableDatum){f->empty_path, false};
		   out->value = FunctionCallInvoke(fcinfo); out->valid = !fcinfo->isnull)
AP_PG_CALL(sift_ap_pipe_filter, (void *pipe, void *callback, void *context, void **out, SiftErrBuf *err),
	*out=sift_agg_pipe_filter_raising(pipe,(int (*)(void *,int))callback,context))
AP_PG_CALL(sift_ap_raise_error, (void *error, SiftErrBuf *err),
	sift_error_throw(error))
AP_PG_CALL(sift_ap_extra_slot, (void *estate, void *desc, void **out, SiftErrBuf *err),
	*out=ExecInitExtraTupleSlot(estate,desc,&TTSOpsVirtual))
void *sift_ap_raise_reader(void) { return (void *) ap_un_raise_read; }

AP_PG_CALL(sift_ap_init_node, (void *plan, void *estate, int64 flags, void **out, SiftErrBuf *err),
	*out=ExecInitNode(plan,estate,flags))
AP_PG_CALL(sift_ap_init_expr, (void *expr, void *state, void **out, SiftErrBuf *err),
	fix_opfuncids(expr); *out=ExecInitExpr(expr,state))
AP_PG_CALL(sift_ap_init_qual, (void *qual, void *state, void **out, SiftErrBuf *err),
	*out=ExecInitQual(qual,state))
AP_PG_CALL(sift_ap_store_virtual, (void *slot, void **out, SiftErrBuf *err),
	*out=ExecStoreVirtualTuple(slot))
AP_PG_CALL(sift_ap_copy_slot, (void *dest, void *src, void **out, SiftErrBuf *err),
	*out=ExecCopySlot(dest,src))
AP_PG_CALL(sift_ap_project, (void *projection, void **out, SiftErrBuf *err),
	*out=ExecProject(projection))
AP_PG_CALL(sift_ap_single_slot, (void *desc, int64 minimal, void **out, SiftErrBuf *err),
	*out=MakeSingleTupleTableSlot(desc,minimal ? &TTSOpsMinimalTuple : &TTSOpsVirtual))
AP_PG_CALL(sift_ap_null_tuple, (void *slot, void **out, SiftErrBuf *err),
	*out=ExecStoreAllNullTuple(slot))
AP_PG_CALL(sift_ap_tupdesc_finalize, (TupleDesc td, SiftErrBuf *err), sift_tupdesc_finalize(td))
AP_PG_CALL(sift_ap_template_desc, (int64 natts, void **out, SiftErrBuf *err),
	*out=CreateTemplateTupleDesc(natts))
AP_PG_CALL(sift_ap_create_estate, (void **out, SiftErrBuf *err),
	*out=CreateExecutorState())
AP_PG_CALL(sift_ap_expr_context, (void *estate, void **out, SiftErrBuf *err),
	*out=CreateExprContext(estate))
AP_PG_CALL(sift_ap_result_desc, (void *state, void **out, SiftErrBuf *err),
	*out=ExecGetResultType(state))
AP_PG_CALL(sift_ap_route_callback, (void **out, SiftErrBuf *err),
	*out=(void *)ap_shared_route_gone_cb)
AP_PG_CALL(sift_ap_end_node, (void *state, SiftErrBuf *err),
	ExecEndNode(state))
AP_PG_CALL(sift_ap_rescan, (void *state, SiftErrBuf *err),
	ExecReScan(state))
AP_PG_CALL(sift_ap_runtime_keys, (void *context, void *keys, int64 count, SiftErrBuf *err),
	ExecIndexEvalRuntimeKeys(context,keys,count))
AP_PG_CALL(sift_ap_custom_rescan, (void *state, SiftErrBuf *err),
	sift_cscan_rescan(state))
AP_PG_CALL(sift_ap_clear_tuple, (void *slot, SiftErrBuf *err),
	ExecClearTuple(slot))
AP_PG_CALL(sift_ap_drop_slot, (void *slot, SiftErrBuf *err),
	ExecDropSingleTupleTableSlot(slot))
AP_PG_CALL(sift_ap_store_minimal, (void *tuple, void *slot, SiftErrBuf *err),
	ExecStoreMinimalTuple(tuple,slot,false))
AP_PG_CALL(sift_ap_init_attribute, (void *desc, int64 att, uint64 ty, SiftErrBuf *err),
	TupleDescInitEntry(desc,att,NULL,ty,-1,0))
AP_PG_CALL(sift_ap_free_estate, (void *estate, SiftErrBuf *err),
	FreeExecutorState(estate))
AP_PG_CALL(sift_ap_proc_node, (void *state, ApProcNode *out, SiftErrBuf *err),
	TupleTableSlot *s=ExecProcNode(state);*out=(ApProcNode){s,TupIsNull(s)})
AP_PG_CALL(sift_ap_eval_switch, (void *expr, void *context, ApEvalValue *out, SiftErrBuf *err), bool nl = false;
		   ExprState *state = expr;
		   out->ty = exprType((Node *) state->expr);
		   out->value = ExecEvalExprSwitchContext(state, context, &nl); out->is_null = nl)
AP_PG_CALL(sift_ap_eval_expr, (void *expr, void *context, ApEvalValue *out, SiftErrBuf *err), bool nl = false;
		   out->value = ExecEvalExpr(expr, context, &nl);
		   out->is_null = nl;
		   out->ty = 0)
AP_PG_CALL(sift_ap_exec_qual, (void *expr, void *context, void *slot, uint64 *out, SiftErrBuf *err),
		   ExprContext *ec = context;
		   TupleTableSlot *saved = ec->ecxt_scantuple;
		   if (slot)
			ec->ecxt_scantuple = slot;
		   *out = ExecQual(expr, ec); ec->ecxt_scantuple = saved)
AP_PG_CALL(sift_ap_slot_info, (void *slot, int64 all, ApSlotInfo *out, SiftErrBuf *err), TupleTableSlot *s = slot;
		   if (all)
			slot_getallattrs(s);
		   *out = (ApSlotInfo){s->tts_values, s->tts_isnull, s->tts_tupleDescriptor, TupIsNull(s),
							   s->tts_tupleDescriptor ? s->tts_tupleDescriptor->natts : 0})
AP_PG_CALL(sift_ap_slot_attr, (void *slot, int64 att, ApEvalValue *out, SiftErrBuf *err), bool nl = false;
		   out->value = slot_getattr(slot, att, &nl);
		   out->is_null = nl;
		   out->ty = 0)
AP_PG_CALL(sift_ap_minimal_tuple, (void *slot, ApMinimalTuple *out, SiftErrBuf *err), bool free_tuple = false;
		   MinimalTuple mt = ExecFetchSlotMinimalTuple(slot, &free_tuple); *out = (ApMinimalTuple){mt, mt->t_len})
AP_PG_CALL(sift_ap_result_count, (void *state, uint64 *out, SiftErrBuf *err),
	*out=ExecGetResultType(state)->natts)
AP_PG_CALL(sift_ap_scope_shell, (void *shell, void *state, int64 write, void **out, SiftErrBuf *err),
		   ApScopeShell *sh = shell;
		   if (write) sh->rs = state; *out = sh->rs)

/* op 405: Irreducible Scope exec leaves (rest in Rust ap_host_e) */
static void
ap_e_scope_exec(ApScopeExec *a)
{
	uint64		sub = a->action;
	uint64		b = a->mode;
	const uint64 *in = (const uint64 *) a->context;
	void	   *p0 = a->scope, *p1 = a->state;

	if (sub == 2)
	{
		if (b == 0)
			a->scope = &ap_union_memo[(int) a->kind];
		else if (b == 1)
		{
			ApUnionMemberMemo *m = (ApUnionMemberMemo *) p0;

			m->memo.used = sift_cache_tick();
			a->action = sift_scope_changed(AP_U2P(in[0]), (int) in[1], m->stamp, AP_U2P(in[2]), 64, AP_U2P(in[3]), 1, NULL, AP_U2P(in[4])) == SIFT_CONN_OK;
		}
		else
		{
			ApUnionMemberMemo *m = p0 != NULL ? (ApUnionMemberMemo *) p0 : &ap_union_memo[SIFT_RING_SLOT(ap_union_memo_ring, AP_UNION_MEMO_N)];
			MemoryContext mcx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache scope union members");

			sift_scope_memo_register(&ap_union_memo_reg, &ap_union_memo_kind);
			a->scope = sift_scope_memo_publish(&m->memo, mcx) ? m : NULL;
			a->state = mcx;
		}
	}
	else if (sub == 3)
	{
		if (b == 8)
			sift_agg_acc_combine(group_acc_op(p0), sift_agg_nan_op(p0), AP_U2P(in[0]), AP_U2P(in[1]));
		else
			sift_phase_visit(sift_resource_id(scope_members_lookup, member_pairs_visits, count));
		a->action = 0;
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
			a->mode = (uint64) (int64) fsum_top(acc);
			if (fsum_top(acc) >= 0)
				fsum_cols(acc, AP_U2P(in[3]));
			a->action = 0;
		}
		else
			a->action =
				in[2] == 0
					? ((sift_agg_agg_takes_nan(ac) ? 1ULL : 0ULL) | (group_sum_wide(ac) ? 2ULL : 0ULL) |
					   (v != NULL && acc_nan_row(v, r) ? 4ULL : 0ULL) | (v != NULL && is_valid(v, r) ? 8ULL : 0ULL))
				: in[2] == 1 ? (acc_wide_set_nan(acc), 0)
				: in[2] == 3 ? (fsum_set_cols(acc, AP_U2P(in[3])), 0)
				: in[2] == 4 ? (v->type == SVEC_NUM256	 ? acc_wide_add_i256(acc, &((const SiftI256 *) v->data)[r])
								: v->type == SVEC_NUM128 ? acc_wide_add_i128(acc, ((const SiftI128 *) v->data)[r])
														 : acc_wide_add_i64(acc, sift_vec_int(v, r)),
								0)
				: in[2] == 5 ? (acc_wide_combine(acc, AP_U2P(in[3])), 0)
				: in[2] == 6 ? (acc_set_i128(acc, (SiftI128){.lo = in[3], .hi = (int64) in[4]}), 0)
							 : (uint64) sift_vec_int(group_sum_narrow(v), r);
	}
}

/* op 406: Irreducible Join exec leaves (rest in Rust ap_host_e) */
static void
ap_e_join_exec(ApJoinExec *a)
{
	uint64		sub = a->action;
	const uint64 *in = (const uint64 *) a->input;
	void	   *p0 = a->join, *p1 = a->context;

	if (sub == 10)
		a->join = sift_asof_open((MemoryContext) p0, (SiftAsofSpec) {.dir = (SiftAsofDir) a->tag, .strict = in[0] != 0}, (SiftAsofNext) p1, (SiftAsofRetain) a->output, AP_U2P(in[1]));
	else if (sub == 11)
	{
		SiftAsofHit h = sift_asof_probe((SiftAsofStream *) p0, a->kind, (a->tag & 1) != 0, a->index, (a->tag & 2) != 0);

		*a = (ApJoinExec) {.action = h.found, .tag = h.tag, .timestamp = (uint64) h.ts};
	}
	else if (sub == 16)
		sift_phase_visit(sift_resource_id(agg_join_collect, small_side_visits, count));
	else if (sub == 17)
		sift_agg_explain((ExplainState *) p0, (const SiftAggExplainStats *) p1, sift_simd_level_name(sift_cpu.active), 0, 0);
	else if (sub == 18)
		*a = (ApJoinExec) {.action = sift_catalog()->am, .tag = sift_catalog()->preagg_am, .timestamp = sift_catalog()->json_build_object_func, .flags = sift_db_has_extension()};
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
	S1Io		io = {.subject = a0, .input = a1, .context = a2, .target = a3, .data = a4, .callback = a5, .mode = i0, .detail = i1};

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

static Plan *
ap_hyb_plan_path(PlannerInfo *r, RelOptInfo *rel, CustomPath *b, List *tl, List *cl, List *cp pg_attribute_unused())
{
	return AP_U2P(ap_s1_call(212, SIFT_U64_PTR(r), SIFT_U64_PTR(rel), SIFT_U64_PTR(b), SIFT_U64_PTR(tl),
							 SIFT_U64_PTR(cl), 0, 0, 0));
}
static Plan *
ap_hyb_agg_plan_path(PlannerInfo *r, RelOptInfo *rel pg_attribute_unused(), CustomPath *b, List *tl,
					 List *cl pg_attribute_unused(), List *cp pg_attribute_unused())
{
	return AP_U2P(ap_s1_call(213, SIFT_U64_PTR(r), SIFT_U64_PTR(b), SIFT_U64_PTR(tl), 0, 0, 0, 0, 0));
}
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

static const CustomExecMethods ap_hyb_exec_m = {.CustomName = "Sift Hybrid Scan",
												.BeginCustomScan = ap_hyb_scan_begin,
												.ExecCustomScan = ap_hyb_scan_exec,
												.EndCustomScan = ap_hyb_scan_end,
												.ReScanCustomScan = ap_hyb_scan_rescan,
												.ExplainCustomScan = ap_hyb_scan_explain,
												.EstimateDSMCustomScan = ap_hyb_scan_est,
												.InitializeDSMCustomScan = ap_hyb_scan_init_dsm,
												.ReInitializeDSMCustomScan = ap_hyb_scan_reinit_dsm,
												.InitializeWorkerCustomScan = ap_hyb_scan_worker};
static const CustomExecMethods ap_hyb_agg_exec_m = {.CustomName = "Sift Hybrid Aggregate",
													.BeginCustomScan = ap_hyb_agg_begin,
													.ExecCustomScan = ap_hyb_agg_exec,
													.EndCustomScan = ap_hyb_agg_end,
													.ReScanCustomScan = ap_hyb_agg_rescan,
													.ExplainCustomScan = ap_hyb_agg_explain,
													.EstimateDSMCustomScan = ap_hyb_agg_est,
													.InitializeDSMCustomScan = ap_hyb_agg_init_dsm,
													.ReInitializeDSMCustomScan = ap_hyb_agg_reinit_dsm,
													.InitializeWorkerCustomScan = ap_hyb_agg_worker,
													.ShutdownCustomScan = ap_hyb_agg_shut};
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
	S1Io		io = {.subject = SIFT_U64_PTR(parse), .input = SIFT_U64_PTR(boundParams)};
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
ap_e_s1_gen(ApStarBuild *a)
{
	uint64		sub = a->action;
	AggGen	   *gen = (AggGen *) a->aggregate;
	AggGenAgg  *ga = (AggGenAgg *) a->context;

	if (sub == 0)
	{
		HeapTuple	tup = SearchSysCache1(AGGFNOID, ObjectIdGetDatum((Oid) a->final_fn));
		HeapTuple	proc = SearchSysCache1(PROCOID, ObjectIdGetDatum((Oid) a->final_fn));
		Form_pg_aggregate ag;
		bool		inull = true;
		Datum		txt;

		SIFT_INVARIANT(HeapTupleIsValid(tup) && HeapTupleIsValid(proc), "cache lookup failed for aggregate %u", (Oid) a->final_fn);
		ag = (Form_pg_aggregate) GETSTRUCT(tup);
		txt = SysCacheGetAttr(AGGFNOID, tup, Anum_pg_aggregate_agginitval, &inull);
		if (!inull)
			txt = PointerGetDatum(DatumGetTextPCopy(txt));
		*a = (ApStarBuild) {
			.action = ag->aggtransfn,
			.final_fn = ag->aggfinalfn,
			.combine_fn = ag->aggcombinefn,
			.serialize_fn = ag->aggserialfn,
			.deserialize_fn = ag->aggdeserialfn,
			.transition_type = ag->aggtranstype,
			.final_extra = ag->aggfinalextra,
			.owner = ((Form_pg_proc) GETSTRUCT(proc))->proowner,
			.kind = (int64) txt,
			.index = inull,
			.object_aggregate = OBJECT_AGGREGATE,
			.object_function = OBJECT_FUNCTION
		};
		ReleaseSysCache(proc);
		ReleaseSysCache(tup);
	}
	else if (sub == 7)
		a->aggregate = ap_gen_init_fn((Oid) a->final_fn, (Expr *) a->aggregate, (FmgrInfo *) a->context, (int) a->kind, (Oid) a->combine_fn, (AggState *) a->input);
	else if (sub == 8)
	{
		bool		nl = false;

		a->action = (uint64) ap_gen_invoke(gen, ga, (FunctionCallInfo) a->input, a->final_fn != 0, a->combine_fn != 0, &nl);
		a->final_fn = nl;
	}
	else if (sub == 9)
	{
		bool		rw = DatumIsReadWriteExpandedObject((Datum) a->final_fn, false, (int16) a->kind);

		a->action = rw && MemoryContextGetParent(DatumGetEOHP((Datum) a->final_fn)->eoh_context) == (MemoryContext) a->aggregate;
		a->final_fn = rw;
	}
	else if (sub == 2)
	{
		AggAcc	   *acc = (AggAcc *) a->input;
		bool		an = (acc->n & AGGGEN_NULL) != 0;

		ga->ffc->args[0].value = MakeExpandedObjectReadOnly((Datum) acc->v0, an, ga->tlen);
		ga->ffc->args[0].isnull = an;
		*a = (ApStarBuild) {.action = (uint64) ga->nfinal | ((uint64) ga->ndirect << 16) | ((uint64) ga->finalfn.fn_strict << 32), .final_fn = an, .combine_fn = 1};
	}
	else if (sub == 5)
	{
		SiftAggGroup *g = (SiftAggGroup *) a->aggregate;

		if (a->kind == 0)
			*a = (ApStarBuild) {
				.aggregate = &g->set[a->final_fn].plain[a->combine_fn],
				.action = (uint64) g->set[a->final_fn].nk | ((uint64) g->set[a->final_fn].plain_row << 32),
				.final_fn = g->set[a->final_fn].ht.capacity,
				.combine_fn = g->off[a->combine_fn]
			};
		else
		{
			uint32		nx = sift_ht_next_occupied(&g->set[a->final_fn].ht, (uint32) a->combine_fn);

			*a = nx < g->set[a->final_fn].ht.capacity ? (ApStarBuild) {.aggregate = sift_ht_ext(&g->set[a->final_fn].ht, &g->set[a->final_fn].ht.slots[nx]) + a->serialize_fn, .action = 1, .final_fn = nx} : (ApStarBuild) {0};
		}
	}
}

typedef struct ApHybridFields
{
	void	   *rs;
	void	   *rs_owned;
	void	   *iinfo;
	void	   *heapslot;
	void	   *tsch;
	void	   *owner;
	void	   *shape;
	void	   *eng;
	void	   *store;
	void	   *fstats;
	void	   *par;
	void	   *vmbuf;
	void	   *matches;
	void	   *vis;
	void	   *out_tid;
	uint64		sb_pages;
} ApHybridFields;

ApHybridFields sift_ap_hybrid_fields(void *shell);

ApHybridFields
sift_ap_hybrid_fields(void *shell)
{
	ApHybShell *sh = shell;

	return (ApHybridFields) {
		.rs = &sh->rs,
		.rs_owned = &sh->rs_owned,
		.iinfo = &sh->iinfo,
		.heapslot = &sh->heapslot,
		.tsch = &sh->tsch,
		.owner = &sh->owner,
		.shape = &sh->shape,
		.eng = &sh->eng,
		.store = &sh->store,
		.fstats = &sh->fstats,
		.par = &sh->par,
		.vmbuf = &sh->vmbuf,
		.matches = &sh->matches,
		.vis = &sh->vis,
		.out_tid = &sh->out_tid,
		.sb_pages = SIFT_SB_PAGES
	};
}

static void
ap_e_s1_exec(ApStarExec *a)
{
	uint64		sub = a->action;
	void	   *p0 = a->state, *p1 = a->input, *p2 = a->context, *p3 = a->output;

	if (sub == 1)
	{
		if (a->kind == 11)
		{
			SiftBatchSel heads;

			sift_agg_step_runs((SiftAggStep *) p0, (const SiftVec *) p1, (const SiftBatchSel *) p2, &heads, (uint16 *) a->slot);
			memcpy(p3, heads.mask, sizeof(heads.mask));
			a->action = heads.n_active;
		}
		else
			a->state = (void *) ((SiftAggBqCol) p0)(p1, &(SiftAggInCol) {.attno = (int) a->value, .typid = (Oid) a->flags, .scale = (int) a->index});
	}
	else if (sub == 3)
	{
		SiftStarLazy *lz = (SiftStarLazy *) p0;

		if (a->kind == 7)
			a->action = ItemPointerIsValid((ItemPointerData *) p1) && table_tuple_fetch_row_version(lz->heap, (ItemPointerData *) p1, lz->snapshot, lz->slot);
		else if (a->kind == 10)
			a->kind = ApplySortComparator((Datum) a->value, a->flags != 0, (Datum) a->count, a->size != 0, &lz->tb_ssup[a->limit]);
		else if (a->index == 1)
			a->action = table_scan_getnextslot((TableScanDesc) p0, ForwardScanDirection, (TupleTableSlot *) p1);
		else
		{
			table_endscan((TableScanDesc) p1);
			a->state = ((SiftAggFirstRow *) p0)->qual;
		}
	}
	else if (sub == 4)
	{
		ApHybShell *sh = (ApHybShell *) p0;
		int64		k = a->kind;

		if (k == 0)
		{
			CustomScan *cs = (CustomScan *) sh->css.ss.ps.plan;
			TupleTableSlot *sl = sh->css.ss.ss_ScanTupleSlot;
			uint64 p[24] = {SIFT_U64_PTR(sh->rs),
							SIFT_U64_PTR(cs),
							SIFT_U64_PTR(sh->css.ss.ss_currentRelation),
							SIFT_U64_PTR(sh->css.ss.ps.state),
							SIFT_U64_PTR(cs->custom_private),
							SIFT_U64_PTR(cs->custom_exprs),
							SIFT_U64_PTR(cs->custom_scan_tlist),
							SIFT_U64_PTR(sh->css.ss.ps.state->es_query_cxt),
							SIFT_U64_PTR(&sh->vis),
							SIFT_U64_PTR(&sh->par),
							SIFT_U64_PTR(&sh->matches),
							SIFT_U64_PTR(&sh->pm),
							SIFT_U64_PTR(&sh->stats),
							SIFT_U64_PTR(&sh->out_tid),
							SIFT_U64_PTR(sl),
							SIFT_U64_PTR(sl->tts_values),
							SIFT_U64_PTR(sl->tts_isnull),
							(uint64) sl->tts_tupleDescriptor->natts,
							SIFT_U64_PTR(sh->css.ss.ps.ps_ExprContext->ecxt_per_tuple_memory),
							(uint64) (int64) work_mem,
							SIFT_U64_PTR(&sh->a_stats),
							SIFT_U64_PTR(&sh->vmbuf),
							SIFT_U64_PTR(sh->css.ss.ps.state->es_snapshot),
							(uint64) cs->scan.scanrelid | ((uint64) cs->scan.plan.parallel_aware << 32)};

			memcpy(p1, p, sizeof(p));
			a->state = sh->rs;
		}
		else if (k == 8)
		{
			SiftArrQuery *aq = MemoryContextAllocZero((MemoryContext) p1, sizeof(SiftArrQuery));

			sift_phase_visit(sift_resource_id(agg_hybrid_arrays, eval_array_visits, count));
			aq->kind = (SiftArrKind) a->count;
			*a = (ApStarExec) {.state = array_create_iterator(DatumGetArrayTypeP((Datum) a->flags), 0, NULL), .input = aq};
		}
		else if (k == 9 && a->value == 2)
		{
			dsa_area   *dsa = sh->css.ss.ps.state->es_query_dsa;
			dsa_pointer dp;

			if ((Size) a->count > sh->shape.shared_bytes)
				ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("hybrid directory exceeds the reserved parallel layout"),
						 errhint("Set max_parallel_workers_per_gather = 0 for this query.")));
			dp = dsa ? dsa_allocate_extended(dsa, (Size) a->count, DSA_ALLOC_NO_OOM) : InvalidDsaPointer;
			if (DsaPointerIsValid(dp))
			{
				memcpy(dsa_get_address(dsa, dp), p1, (Size) a->count);
				a->state = dsa_get_address(dsa, dp);
			}
			a->action = (uint64) dp;
		}
		else if (k == 9 && a->value == 3)
		{
			MemoryContext old = MemoryContextSwitchTo((MemoryContext) a->slot);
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
			a->state = p3;
			a->action = got;
		}
		else if (k == 10 && a->value == 8)
			a->action = IsMVCCSnapshot(sh->css.ss.ps.state->es_snapshot) && VM_ALL_VISIBLE((Relation) p1, (BlockNumber) a->size, &sh->vmbuf);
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

AP_PG_CALL(sift_ap_json_scalar, (void *data, uint64 length, bool render, ApJsonScalar *out, SiftErrBuf *err),
	Jsonb *jb = memcpy(palloc((uint32) length), data, (uint32) length);
	JsonbValue value;

	if (!JsonbExtractScalar(&jb->root, &value))
		*out = (ApJsonScalar) {.data = render ? JsonbToCString(NULL, &jb->root, (int) length) : NULL};
	else
		*out = (ApJsonScalar) {
			.scalar = true,
			.kind = value.type,
			.data = value.type == jbvString ? value.val.string.val : value.type == jbvNumeric ? (void *) value.val.numeric : NULL,
			.length = value.type == jbvString ? value.val.string.len : 0,
			.boolean = value.type == jbvBool && value.val.boolean
		};
)
AP_PG_CALL(sift_ap_parse_input, (void *input, void *text, ApRecordValue *out, SiftErrBuf *err),
	ErrorSaveContext esc = {.type = T_ErrorSaveContext};
	Datum value = 0;

	out->valid = DirectInputFunctionCallSafe((PGFunction) input, (char *) text, InvalidOid, -1, (Node *) &esc, &value);
	out->value = (uint64) value;
)
AP_PG_CALL(sift_ap_session_zone, (void *name, void **out, SiftErrBuf *err),
	*out = zone_open(name, session_timezone);
)
AP_PG_CALL(sift_ap_window_run, (void *context, void *spec, void *source, void *carry, void *emit, void *arg, void **out, SiftErrBuf *err),
	SiftAggWindowRun *r = MemoryContextAllocAligned(context, sizeof(*r), _Alignof(SiftAggWindowRun), MCXT_ALLOC_ZERO);

	r->fd = (ApWinRunFeed) {.src = source, .spec = spec, .carry = carry};
	r->w = sift_window_create(context, &((const SiftAggWindowSpec *) spec)->win, (uint64) work_mem * 1024 / 4,
							  ap_win_feed_next, ((SiftAggSource *) source)->skip ? ap_win_feed_skip : NULL,
							  &r->fd, (SiftWinEmit) emit, arg);
	*out = r;
)
AP_PG_CALL(sift_ap_datebin_check, (uint64 status, SiftErrBuf *err),
	if (status != SDB_OK)
		ereport(ERROR, (errcode(status == SDB_STRIDE_MONTHS ? ERRCODE_FEATURE_NOT_SUPPORTED : ERRCODE_DATETIME_VALUE_OUT_OF_RANGE),
						errmsg("%s", sift_datebin_message((SiftDateBinStatus) status))));
)
AP_PG_CALL(sift_ap_bigint_overflow, (SiftErrBuf *err),
	ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("bigint out of range")));
)

AP_PG_CALL(sift_ap_scope_exec, (ApScopeExec *a, SiftErrBuf *err), ap_e_scope_exec(a))
SiftStatus
sift_ap_join_exec(ApJoinExec *a, SiftErrBuf *err)
{
	SiftStatus	st;

	if (a->action == 18 && sift_catalog_state != SIFT_CATALOG_UNKNOWN)
	{
		ap_e_join_exec(a);
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		ap_e_join_exec(a);
	}
	SIFT_HOST_CATCH();
	return st;
}
AP_PG_CALL(sift_ap_star_build, (ApStarBuild *a, SiftErrBuf *err), ap_e_s1_gen(a))
AP_PG_CALL(sift_ap_star_exec, (ApStarExec *a, SiftErrBuf *err), ap_e_s1_exec(a))
