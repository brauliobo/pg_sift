/*
 * src/host_pg/f1_pg_index_scan.c - Thin SIFT_HOST_TRY-guarded PG C-API leaf dispatcher,
 * callback trampolines, and globals for Format 1 AM scan, build, btree, and choices.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include <sys/statvfs.h>
#include "access/nbtree.h"
#include "access/relscan.h"
#include "catalog/indexing.h"
#include "catalog/pg_am.h"
#include "catalog/pg_operator_d.h"
#include "commands/progress.h"
#include "commands/tablespace.h"
#include "common/pg_prng.h"
#include "executor/instrument.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "parser/parsetree.h"
#include "pgstat.h"
#include "storage/read_stream.h"
#include "utils/datum.h"
#include "utils/guc.h"
#include "utils/selfuncs.h"
#include "utils/tuplesort.h"
#include "agg/safety.h"
#include "agg/settings.h"
#include "col/am/int.h"
#include "col/f1/amscan/int.h"
#include "col/f1/amscan/ord_merge_int.h"
#include "col/f1/build/int.h"
#include "col/f1/conn/conn.h"
#include "col/f1/xstamp.h"
#include "core/bounds.h"
#include "core/build_progress.h"
#include "core/cachebudget.h"
#include "core/int_key.h"
#include "core/opclass.h"
#include "core/test_phase.h"
bool		sift_enable_col_scan = true;
#ifdef SIFT_TESTING
int64		sift_col_key_sorts;
bool		sift_test_no_log_hide = false;
uint64		sift_test_col_log_hidden_count = 0;
#endif
typedef struct F1A1Publish
{
	SiftSegEntry *segs;
	int			nsegs;
} F1A1Publish;
extern uint64 sift_rs_f1a1_cb(uint32 id, void *a, void *b, void *c, void *d, uint64 u);
extern SiftStatus sift_rs_f1a1_cb_try(uint32 id, void *a, void *b, void *c, void *d, uint64 u, uint64 *out, SiftErrBuf *err);
extern void sift_rs_ordm_release(void *arg);
static set_rel_pathlist_hook_type prev_pathlist_hook;
static ColScanAcc *f1a1_scan_acc;
static uint64
f1a1_cb_call(uint32 id, void *a, void *b, void *c, void *d, uint64 u)
{
	uint64		out = 0;
	SIFT_RS_CALL(NULL, sift_rs_f1a1_cb_try(id, a, b, c, d, u, &out, &_sift_eb));
	return out;
}
static uint64 f1a1_gbuf_oldest(void *c pg_attribute_unused()) { return sift_rs_f1a1_cb(0, NULL, NULL, NULL, NULL, 0); }
static void f1a1_adjust_indexes(PlannerInfo *root, Oid relid pg_attribute_unused(), RelOptInfo *rel) { (void) f1a1_cb_call(1, root, rel, NULL, NULL, 0); }
static void f1a1_build_cb(Relation idx pg_attribute_unused(), ItemPointer tid, Datum *v, bool *isn, bool alive, void *st) { (void) f1a1_cb_call(3, st, tid, v, isn, alive ? 1 : 0); }
static void f1a1_price_cb(Relation idx pg_attribute_unused(), ItemPointer tid, Datum *v, bool *isn, bool alive, void *st) { (void) f1a1_cb_call(4, st, tid, v, isn, alive ? 1 : 0); }
static void f1a1_sample_cb(Relation idx pg_attribute_unused(), ItemPointer tid, Datum *v, bool *isn, bool alive, void *st) { (void) f1a1_cb_call(5, st, tid, v, isn, alive ? 1 : 0); }
static BlockNumber f1a1_probe_next(ReadStream *s pg_attribute_unused(), void *d, void *pb) { return (BlockNumber) sift_rs_f1a1_cb(6, d, pb, NULL, NULL, 0); }
static BlockNumber f1a1_feed_next(ReadStream *s pg_attribute_unused(), void *d, void *pb) { return (BlockNumber) f1a1_cb_call(7, d, pb, NULL, NULL, 0); }
static bool
f1a1_gbuf_evict(void *c pg_attribute_unused())
{
	void	   *p = (void *) (uintptr_t) sift_rs_f1a1_cb(2, NULL, NULL, NULL, NULL, 0);
	if (p == NULL)
		return false;
	sift_cache_free(p);
	return true;
}
static void
f1a1_set_rel_pathlist(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	if (prev_pathlist_hook)
		prev_pathlist_hook(root, rel, rti, rte);
	if (sift_enable_col_scan)
		(void) f1a1_cb_call(13, root, rel, NULL, NULL, 0);
}
static void
f1a1_scan_add(int leaf, int kind, const SiftCcScanSum *chosen, const SiftCcScanSum *kept)
{
	if (leaf >= SIFT_COL_SCAN_LEAVES)
		return;
	SpinLockAcquire(&f1a1_scan_acc->mutex);
	for (int i = 0; i < 2; i++)
	{
		SiftCcScanSum *to = &f1a1_scan_acc->sum[kind][leaf][i];
		const SiftCcScanSum *fr = i == 0 ? chosen : kept;
		to->n += fr->n;
		to->raw += fr->raw;
		to->z += fr->z;
		to->l += fr->l;
	}
	SpinLockRelease(&f1a1_scan_acc->mutex);
}
static void
f1a1_publish_cb(SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra pg_attribute_unused(), void *arg)
{
	F1A1Publish *p = arg;
	memcpy(dir->segs, p->segs, p->nsegs * sizeof(SiftSegEntry));
	dir->nsegs = p->nsegs;
	for (int i = 0; i < p->nsegs; i++)
	{
		meta->ndocs += (p->segs[i].flags & SIFT_SEG_SCOPE) ? 0 : p->segs[i].ndocs;
		meta->next_gen = Max(meta->next_gen, p->segs[i].gen + 1);
	}
}
static bool
f1a1_exec_param_of_parent(Node *n, PlannerInfo *root)
{
	if (n == NULL)
		return false;
	if (IsA(n, Param) && ((Param *) n)->paramkind == PARAM_EXEC)
	{
		for (PlannerInfo *up = root->parent_root; up != NULL; up = up->parent_root)
		{
			foreach_node(PlannerParamItem, ppi, up->plan_params)
			{
				if (ppi->paramId == ((Param *) n)->paramid)
					return true;
			}
		}
		return false;
	}
	return expression_tree_walker(n, f1a1_exec_param_of_parent, root);
}
SIFT_REL_INFO_HOOK(col_scan, f1a1_adjust_indexes)
static const SiftCacheKind f1a1_gbuf_kind = {"agg_cursors", f1a1_gbuf_oldest, f1a1_gbuf_evict, NULL};
static void
f1a1_clause_info(SiftF1APgReq *r)
{
	const void *node = r->p[0];

	switch (r->i32[2])
	{
		case 0:
			r->i32[3] = ((const IndexClause *) node)->indexcol;
			r->p[1] = ((const IndexClause *) node)->indexquals;
			break;
		case 1:
		{
			const RestrictInfo *ri = node;

			r->p[1] = ri->clause;
			r->p[2] = ri->required_relids;
			r->b[0] = ri->pseudoconstant;
			break;
		}
		case 2:
			r->p[1] = ((const TargetEntry *) node)->expr;
			r->p[2] = ((const TargetEntry *) node)->resname;
			break;
		default:
		{
			RangeTblEntry *rte = planner_rt_fetch(r->u32[0], (PlannerInfo *) r->p[0]);

			r->u32[1] = rte->relid;
			r->b[0] = rte->inh;
			break;
		}
	}
}

SiftStatus
sift_f1a1_op(uint32 op, SiftF1APgReq *r, SiftErrBuf *err)
{
	const int32 k = r->i32[0], m = r->i32[1];
	SiftStatus	st;

	SIFT_HOST_TRY(err, st)
	{
		if (op == 0)
		{
			if (k == 0)
			{
				if (m == 0)
					sift_cache_register(&f1a1_gbuf_kind);
				else if (m == 1)
				{
					col_scan_install();
					prev_pathlist_hook = set_rel_pathlist_hook;
					set_rel_pathlist_hook = f1a1_set_rel_pathlist;
				}
				else if (m == 2)
					sift_phase_visit(sift_resource_id(col_ordered_spill, ord_spill_visits, count));
				else if (m == 3)
				{
					SiftOrdMerge *g = r->p[1];
					g->release.func = sift_rs_ordm_release;
					g->release.arg = g;
					MemoryContextRegisterResetCallback(r->p[0], &g->release);
				}
				else if (m == 4)
				{
					SiftErrCtx	ctx;
					sift_errctx_push(&ctx, r->u32[0]);
					r->u64[1] = f1a1_cb_call(r->u32[1], r->p[0], r->p[1], r->p[2], r->p[3], r->u64[0]);
					sift_errctx_pop(&ctx);
				}
				else if (m == 5)
				{
					r->u64[0] = (uint64) work_mem;
					r->f64[0] = seq_page_cost;
					r->f64[1] = cpu_tuple_cost;
					r->f64[2] = cpu_index_tuple_cost;
					r->f64[3] = cpu_operator_cost;
					r->b[0] = sift_enable_col_scan;
					r->b[1] = sift_enable_agg;
					r->u32[0] = sift_col_am_oid();
				}
				else
				{
					r->b[0] = false;
#ifdef SIFT_TESTING
					(r->i32[2] == 0 ? (void) (r->b[0] = sift_test_col_gorder_noskip) : r->i32[2] == 1 ? (void) (sift_col_gdead_stat[2] += r->u64[0]) : r->i32[2] == 2 ? (void) (r->b[0] = sift_test_no_log_hide) : r->i32[2] == 3 ? (void) (++sift_test_col_log_hidden_count) : r->i32[2] == 4 ? (void) (++sift_col_key_sorts) : r->i32[2] == 5 ? sift_col_test_inval(r->p[0]) : sift_test_phase_wait(r->i32[3]));
#endif
				}
			}
			else if (k == 1)
			{
				IndexScanDesc sc = r->p[0];
				if (m == 0)
				{
					Relation	idx = r->p[0];
					ColScanOpaque *so = palloc0(sizeof(ColScanOpaque));
					sc = RelationGetIndexScan(idx, r->i32[2], r->i32[3]);
					so->hdr.ops = &sift_col_f1_ops;
					so->cxt = AllocSetContextCreate(CurrentMemoryContext, "sift_col scan", ALLOCSET_DEFAULT_SIZES);
					so->scx = AllocSetContextCreate(CurrentMemoryContext, "sift_col scan source", ALLOCSET_DEFAULT_SIZES);
					so->batch = AllocSetContextCreate(so->cxt, "sift_col scan batch", ALLOCSET_DEFAULT_SIZES);
					sc->opaque = so;
					sc->xs_itupdesc = RelationGetDescr(idx);
					so->project = sift_col_ioss_take(idx, &so->ordered, &so->ordpair, &so->want);
					r->p[1] = sc;
				}
				else if (m == 1)
				{
					r->p[1] = sc->opaque;
					r->p[2] = sc->indexRelation;
					r->p[3] = sc->xs_snapshot;
					r->p[4] = sc->xs_itupdesc;
					r->p[5] = sc->keyData;
					r->i32[2] = sc->numberOfKeys;
					r->b[0] = sc->xs_want_itup;
					r->b[1] = sc->xs_snapshot != NULL && sc->xs_snapshot->snapshot_type == SNAPSHOT_MVCC;
				}
				else if (m == 2 && r->p[1] && sc->numberOfKeys > 0)
					memcpy(sc->keyData, r->p[1], sc->numberOfKeys * sizeof(ScanKeyData));
				else if (m == 3)
				{
					ItemPointerSet(&sc->xs_heaptid, r->u32[0], (OffsetNumber) r->u32[1]);
					sc->xs_recheck = r->b[0];
					if (r->b[1])
					{
						((IndexTuple) r->p[1])->t_tid = sc->xs_heaptid;
						sc->xs_itup = r->p[1];
					}
				}
			}
			else if (k == 2)
			{
				if (m == 0)
				{
					IndexTuple	t = index_form_tuple(r->p[0], r->p[1], r->p[2]);
					r->p[3] = t;
					r->u64[0] = (uint64) IndexInfoFindDataOffset(t->t_info);
					r->u64[1] = (uint64) IndexTupleSize(t);
				}
				else if (m == 1)
				{
					Form_pg_attribute a = TupleDescAttr((TupleDesc) r->p[0], r->i32[2]);
					r->u32[0] = a->atttypid;
					r->i32[3] = a->attlen;
					r->b[0] = a->attbyval;
					r->u64[1] = (uint64) att_align_nominal((Size) r->u64[0], a->attalign);
				}
				else if (m == 2)
				{
					const ScanKeyData *sk = &((IndexScanDesc) r->p[0])->keyData[r->i32[2]];
					r->i32[3] = sk->sk_attno;
					r->i32[4] = sk->sk_strategy;
					r->i32[5] = sk->sk_flags;
					r->u64[0] = (uint64) sk->sk_argument;
				}
				else if (m == 3)
				{
					ColKeys		ck = {.defs = r->p[1], .ndefs = r->i32[2], .first = r->p[2], .idesc = RelationGetDescr((Relation) r->p[3])};
					r->b[0] = scan_preds(r->p[0], &ck, r->p[4]);
					r->b[1] = ck.recheck;
				}
				else if (m == 4)
				{
					if (r->i32[2] == 1)
					{
						pgstat_count_index_scan((Relation) r->p[0]);
						sift_col_scan_note(r->p[0], r->p[1]);
						sift_count_search((IndexScanDesc) r->p[2]);
					}
					else
						(r->i32[2] == 0 ? tbm_add_tuples(r->p[0], r->p[1], r->i32[3], r->b[0]) : r->i32[2] == 2 ? (void) (r->i64[0] = sift_int_key(r->u32[0], (Datum) r->u64[0])) : r->i32[2] == 3 ? (void) (r->u64[0] = r->b[0] ? (uint64) sift_f4_datum(r->f64[0]) : r->b[1] ? (uint64) PointerGetDatum(cstring_to_text_with_len(r->p[0], r->u32[0])) : (uint64) datumCopy((Datum) r->u64[0], r->b[2], (int16) r->i32[3])) : r->i32[2] == 4 ? sift_col_begin(r->p[0], r->p[1], r->i32[3], 0, PG_UINT32_MAX) : (void) (r->i32[3] = (int32) sift_tomb_verdict(r->p[0], r->p[1])));
				}
			}
			else
			{
				if (m == 0)
				{
					TupleDesc	td = CreateTemplateTupleDesc(3);
					AttrNumber	att[3] = {1, 2, 3};
					Oid			opid = r->b[0] ? 413 : Int8LessOperator;
					Oid			ops[3] = {opid, opid, opid};
					Oid			coll[3] = {InvalidOid, InvalidOid, InvalidOid};
					bool		nf[3] = {r->b[0], r->b[0], r->b[0]};
					int			sk = r->b[1] ? 0 : 1;
					MemoryContext old = MemoryContextSwitchTo(r->p[0]);
					for (int i = 1; i <= 3; i++)
						TupleDescInitEntry(td, i, "c", INT8OID, -1, 0);
					sift_tupdesc_finalize(td);
					r->p[2] = MakeSingleTupleTableSlot(td, &TTSOpsVirtual);
					r->p[3] = MakeSingleTupleTableSlot(td, &TTSOpsMinimalTuple);
					r->p[1] = tuplesort_begin_heap(td, 3 - sk, att + sk, ops + sk, coll + sk, nf + sk, (int) r->u64[0], NULL, TUPLESORT_NONE);
					MemoryContextSwitchTo(old);
				}
				else if (m == 1)
				{
					TupleTableSlot *sl = r->p[1];
					ExecClearTuple(sl);
					sl->tts_values[0] = Int64GetDatum(r->i64[0]);
					sl->tts_values[1] = Int64GetDatum(r->i64[1]);
					sl->tts_values[2] = Int64GetDatum((int64) r->u64[0]);
					sl->tts_isnull[0] = false;
					sl->tts_isnull[1] = r->b[0];
					sl->tts_isnull[2] = false;
					ExecStoreVirtualTuple(sl);
					tuplesort_puttupleslot(r->p[0], sl);
				}
				else if (m == 2)
				{
					TupleTableSlot *sl = r->p[1];
					r->b[0] = tuplesort_gettupleslot(r->p[0], true, false, sl, NULL);
					if (r->b[0])
					{
						slot_getallattrs(sl);
						r->i64[0] = DatumGetInt64(sl->tts_values[0]);
						r->b[1] = sl->tts_isnull[1];
						r->i64[1] = r->b[1] ? 0 : DatumGetInt64(sl->tts_values[1]);
						r->u64[0] = (uint64) DatumGetInt64(sl->tts_values[2]);
					}
				}
				else
					(r->b[0] ? tuplesort_end(r->p[0]) : tuplesort_performsort(r->p[0]));
			}
		}
		else if (op == 1)
		{
			if (k == 0)
			{
				if (m == 0)
				{
					GenericCosts gc = {0};
					genericcostestimate(r->p[0], r->p[1], r->f64[0], &gc);
					r->f64[1] = gc.numIndexTuples;
					r->f64[2] = gc.indexSelectivity;
					r->f64[3] = gc.num_sa_scans;
				}
				else if (m == 1)
					r->f64[0] = r->b[0] ? clauselist_selectivity(r->p[0], r->p[1], r->u32[0], JOIN_INNER, NULL) : r->b[1] ? clause_selectivity(r->p[0], r->p[1], r->u32[0], JOIN_INNER, NULL) : r->b[2] ? estimate_array_length(r->p[0], r->p[1]) : estimate_num_groups(r->p[0], list_make1(r->p[1]), r->f64[1], NULL, NULL);
				else if (m == 2)
					r->b[0] = r->i32[2] == 0 ? has_useful_pathkeys(r->p[0], r->p[1]) : r->i32[2] == 1 ? agg_rel_security_ok(r->p[0], r->p[1]) : r->i32[2] == 2 ? contain_volatile_functions(r->p[0]) : r->i32[2] == 3 ? agg_unplanned_node_may_raise(r->p[0]) : r->i32[2] == 4 ? contain_vars_of_level(r->p[0], 0) : r->i32[2] == 5 ? equal(r->p[0], r->p[1]) : f1a1_exec_param_of_parent(r->p[0], r->p[1]);
				else if (m == 3)
					r->u32[1] = r->i32[2] == 0 ? sift_col_index_oid_engine(r->u32[0]) : r->i32[2] == 1 ? exprType(r->p[0]) : r->i32[2] == 2 ? get_element_type(r->u32[0]) : r->i32[2] == 3 ? sift_default_btree_opclass(r->u32[0]) : r->i32[2] == 4 ? get_opclass_family(r->u32[0]) : r->i32[2] == 5 ? get_opfamily_member(r->u32[0], r->u32[2], r->u32[2], (StrategyNumber) r->i32[3]) : (uint32) get_op_opfamily_strategy(r->u32[0], r->u32[2]);
				else if (m == 4)
					r->p[2] = r->b[0] ? (void *) estimate_expression_value(r->p[0], r->p[1]) : (void *) get_opname(r->u32[0]);
				else
				{
					r->b[0] = xtime_pair(r->u32[0], r->u32[1]);
					if (r->b[1])
						r->i32[2] = xtime_bound(r->u32[0], r->u32[1], (Datum) r->u64[0], &r->i32[3], &r->i64[0]);
				}
			}
			else if (k == 1)
			{
				if (m == 0)
				{
					Node	   *n = r->p[0];
					r->i32[2] = !n ? 0 : IsA(n, OpExpr) ? 1 : IsA(n, ScalarArrayOpExpr) ? 2 : IsA(n, NullTest) ? 3 : IsA(n, Const) ? 4 : IsA(n, Var) ? 5 : IsA(n, RelabelType) ? 6 : IsA(n, BoolExpr) ? 7 : IsA(n, List) ? 8 : IsA(n, IndexPath) ? 9 : IsA(n, RestrictInfo) ? 10 : IsA(n, Param) ? 11 : -1;
					if (n && (IsA(n, OpExpr) || IsA(n, ScalarArrayOpExpr)))
					{
						r->u32[0] = IsA(n, OpExpr) ? ((OpExpr *) n)->opno : ((ScalarArrayOpExpr *) n)->opno;
						r->u32[1] = IsA(n, OpExpr) ? ((OpExpr *) n)->inputcollid : ((ScalarArrayOpExpr *) n)->inputcollid;
						r->p[1] = IsA(n, OpExpr) ? ((OpExpr *) n)->args : ((ScalarArrayOpExpr *) n)->args;
						r->b[0] = IsA(n, ScalarArrayOpExpr) && ((ScalarArrayOpExpr *) n)->useOr;
						r->b[1] = OidIsValid(r->u32[1]) && get_collation_isdeterministic(r->u32[1]);
					}
					else if (n && IsA(n, NullTest))
					{
						r->p[1] = (void *) ((NullTest *) n)->arg;
						r->b[0] = ((NullTest *) n)->argisrow;
						r->b[1] = ((NullTest *) n)->nulltesttype == IS_NULL;
					}
					else if (n && IsA(n, Const))
					{
						r->u32[0] = ((Const *) n)->consttype;
						r->u64[0] = (uint64) ((Const *) n)->constvalue;
						r->b[0] = ((Const *) n)->constisnull;
					}
					else if (n && IsA(n, Var))
					{
						r->i32[3] = ((Var *) n)->varno;
						r->i32[4] = ((Var *) n)->varattno;
						r->i32[5] = ((Var *) n)->varlevelsup;
						r->u32[0] = ((Var *) n)->vartype;
					}
					else if (n && (IsA(n, RelabelType) || IsA(n, BoolExpr) || IsA(n, RestrictInfo)))
					{
						r->p[1] = IsA(n, RelabelType) ? (void *) ((RelabelType *) n)->arg : IsA(n, BoolExpr) ? (void *) ((BoolExpr *) n)->args : (void *) ((RestrictInfo *) n)->clause;
						r->u32[0] = IsA(n, RelabelType) ? ((RelabelType *) n)->resulttype : InvalidOid;
						r->b[0] = IsA(n, BoolExpr) && ((BoolExpr *) n)->boolop == AND_EXPR;
						r->b[1] = IsA(n, BoolExpr) && ((BoolExpr *) n)->boolop == OR_EXPR;
					}
				}
				else if (m == 1)
				{
					IndexPath  *ip = r->p[0];
					Path	   *path = &ip->path;

					r->p[1] = ip->indexinfo;
					r->p[2] = ip->indexclauses;
					r->p[3] = ip->indexorderbys;
					r->p[4] = ip->indexorderbycols;
					r->p[5] = path->pathkeys;
					r->p[6] = PATH_REQ_OUTER(path);
					r->b[0] = path->pathtype == T_IndexScan;
					r->b[1] = path->pathtype == T_IndexOnlyScan;
					r->i32[3] = (int32) ip->indexscandir;
					r->f64[0] = path->total_cost;
				}
				else if (m == 2)
				{
					IndexOptInfo *ii = r->p[0];
					r->p[1] = ii->rel;
					r->p[2] = ii->indextlist;
					r->p[3] = ii->opfamily;
					r->p[4] = ii->indexkeys;
					r->p[5] = ii->indexcollations;
					r->p[6] = ii->canreturn;
					r->p[7] = ii->opcintype;
					r->u32[0] = ii->indexoid;
					r->u32[1] = ii->relam;
					r->i32[2] = ii->nkeycolumns;
					r->i32[3] = ii->ncolumns;
					r->f64[0] = (double) ii->pages;
					r->b[0] = ii->hypothetical;
					r->b[1] = ii->indpred != NIL;
					if (r->b[2])
						ii->amhasgetbitmap = false;
					if (r->b[3])
						ii->amhasgettuple = false;
				}
				else if (m == 3)
				{
					RelOptInfo *rel = r->p[0];
					if (r->b[0])
						rel->indexlist = r->p[7];
					r->p[1] = rel->reltarget ? rel->reltarget->exprs : NIL;
					r->p[2] = rel->baserestrictinfo;
					r->p[3] = rel->indexlist;
					r->p[4] = rel->pathlist;
					r->p[5] = rel->relids;
					r->p[6] = rel->lateral_relids;
					r->u32[0] = rel->relid;
					r->i32[2] = (int32) rel->reloptkind;
					r->f64[0] = (double) rel->pages;
					r->f64[1] = rel->tuples;
					r->f64[2] = rel->rows;
				}
				else if (m == 4)
				{
					PlannerInfo *root = r->p[0];
					Query	   *q = root->parse;
					r->p[1] = root->parent_root;
					r->p[2] = root->simple_rel_array;
					r->p[3] = q->targetList;
					r->p[4] = q->jointree;
					r->p[5] = q->havingQual;
					r->p[6] = q->jointree ? q->jointree->quals : NULL;
					r->p[7] = q->jointree ? q->jointree->fromlist : NIL;
					r->b[0] = root->parent_root != NULL && root->parent_root->simple_rel_array == NULL;
					r->b[1] = q->hasAggs || q->groupClause != NIL || q->groupingSets != NIL || q->distinctClause != NIL || q->hasWindowFuncs;
					r->b[2] = q->groupClause == NIL && q->groupingSets == NIL && q->distinctClause == NIL && !q->hasWindowFuncs && q->sortClause == NIL;
					r->b[3] = q->sortClause != NIL && (q->limitCount != NULL || q->limitOffset != NULL);
					r->b[4] = q->hasSubLinks || q->hasRowSecurity;
				}
				else
					f1a1_clause_info(r);
			}
			else if (k == 2)
			{
				if (m == 0)
				{
					ArrayType  *arr = DatumGetArrayTypeP((Datum) r->u64[0]);
					Oid			et = ARR_ELEMTYPE(arr);
					r->p[1] = arr;
					r->u32[0] = et;
					r->u32[1] = (uint32) VARSIZE(arr);
					r->i32[2] = ArrayGetNItems(ARR_NDIM(arr), ARR_DIMS(arr));
					if (r->b[0])
					{
						int16		ln;
						bool		bv;
						char		al;
						Datum	   *el = NULL;
						bool	   *nl = NULL;
						int			n = 0;
						get_typlenbyvalalign(et, &ln, &bv, &al);
						deconstruct_array(arr, et, ln, bv, al, &el, &nl, &n);
						r->p[2] = el;
						r->p[3] = nl;
						r->i32[3] = n;
					}
				}
				else
				{
					text	   *t = DatumGetTextPP((Datum) r->u64[0]);
					r->p[1] = VARDATA_ANY(t);
					r->u32[0] = (uint32) VARSIZE_ANY_EXHDR(t);
				}
			}
			else
			{
				if (m == 0)
				{
					Bitmapset  *bm = r->p[0];
					pull_varattnos(r->p[1], r->u32[0], &bm);
					r->p[0] = bm;
				}
				else if (m == 1)
				{
					int32		w = r->i32[2];
					if (w <= 4)
						r->p[2] = w == 0 ? (void *) bms_copy(r->p[0]) : w == 1 ? (void *) bms_del_member(r->p[0], r->i32[3]) : w == 2 ? (void *) bms_add_member(r->p[0], r->i32[3]) : w == 3 ? (void *) bms_union(r->p[0], r->p[1]) : (void *) lappend(r->p[0], r->p[1]);
					else if (w <= 7)
						r->b[0] = w == 5 ? bms_is_member(r->i32[3], r->p[0]) : w == 6 ? bms_is_empty(r->p[0]) : bms_equal(r->p[0], r->p[1]);
					else if (w == 8)
						r->i32[4] = bms_next_member(r->p[0], r->i32[3]);
					else
						r->p[2] = w == 9 ? (void *) list_concat(r->p[0], r->p[1]) : w == 10 ? (void *) list_make1(r->p[0]) : w == 11 ? (void *) list_delete_nth_cell(r->p[0], r->i32[3]) : (void *) lappend_oid(r->p[0], r->u32[0]);
				}
				else if (m == 2)
				{
					const IndexOptInfo *ii = r->p[0];
					IndexOptInfo *oi = makeNode(IndexOptInfo);
					memcpy(oi, ii, sizeof(IndexOptInfo));
					oi->amhasgettuple = true;
					oi->indextlist = NIL;
					foreach_node(TargetEntry, te, ii->indextlist)
					{
						te = flatCopyTargetEntry(te);
						if (oi->indextlist == NIL)
							te->resname = pstrdup(r->p[1]);
						oi->indextlist = lappend(oi->indextlist, te);
					}
					r->p[2] = oi;
				}
				else if (m == 3)
				{
					IndexClause *ic = makeNode(IndexClause);
					ic->rinfo = r->p[0];
					ic->indexquals = list_make1(r->p[0]);
					r->p[1] = list_make1(ic);
				}
				else if (m == 4)
					r->p[4] = r->b[0] ? (void *) build_expression_pathkey(r->p[0], r->p[1], r->u32[0], r->p[2], false) : r->b[1] ? (void *) truncate_useless_pathkeys(r->p[0], r->p[1], r->p[2]) : r->b[2] ? (void *) create_index_path(r->p[0], r->p[1], r->p[2], r->p[3], r->p[4], r->p[5], (ScanDirection) r->i32[2], r->b[3], r->p[6], r->f64[0], false) : (void *) create_bitmap_heap_path(r->p[0], r->p[1], r->p[2], r->p[3], 1.0, 0);
				else
					add_path(r->p[0], r->p[1]);
			}
		}
		else if (op == 2)
		{
			if (k == 0)
			{
				if (m == 0)
					r->p[3] = r->i32[2] == 0 ? (void *) sift_wt_begin(r->p[0], (SiftWriteMode) r->i32[3]) : r->i32[2] == 1 ? (void *) sift_col_merge_from(r->p[0], r->p[1], r->p[2], r->i32[3], r->i32[4], &r->i32[5]) : r->i32[2] == 2 ? (void *) sift_conn_fill_begin(r->p[0], r->p[1], r->u64[0]) : (void *) sift_scope_specs(r->p[0]);
				else if (m == 1)
					(r->i32[2] == 0 ? sift_wt_finish(r->p[0]) : r->i32[2] == 1 ? sift_wt_release(r->p[0], r->p[1], r->i32[3]) : r->i32[2] == 2 ? sift_store_init_meta_ex(r->p[0], 0, 0, r->u32[0], SIFT_COL_META_FLAG) : r->i32[2] == 3 ? sift_conn_fill_end(r->p[0]) : r->i32[2] == 4 ? sift_cbatch_add(r->p[0], r->p[1]) : r->i32[2] == 5 ? sift_cbatch_add_scoped(r->p[0], r->p[1], r->u32[0], r->i32[3], r->i64[0], r->p[2]) : r->i32[2] == 6 ? sift_list_lookup_format1(r->p[0]) : sift_col_track_reconcile(r->p[0]));
				else if (m == 2)
				{
					F1A1Publish pub = {r->p[1], r->i32[2]};
					sift_dir_update(r->p[0], &(SiftDirChange) {.fn = f1a1_publish_cb, .arg = &pub, .nadd = r->i32[2], .extra = InvalidBuffer});
				}
				else if (m == 3)
					(r->b[0] ? sift_col_merge_slice(r->p[0], r->p[1], r->i32[2], r->u32[0], r->i32[3], r->i32[4], r->i32[5], r->p[2]) : sift_col_merge_switch(r->p[0], r->p[1], r->i32[2], r->p[2], r->i32[3], r->i64[0], 0, r->i32[4], NULL, NULL));
				else if (m == 4)
					r->u64[0] = r->b[0] ? (uint64) sift_col_merge_writer_budget(r->i32[2]) : (uint64) sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, r->i32[2], r->i32[3]);
				else
				{
					SiftScopeSpecs *sp = sift_scope_specs(r->p[0]);
					r->p[1] = sp;
					r->f64[0] = sp && r->i32[2] >= 0 && r->i32[2] < sp->n ? sp->s[r->i32[2]]->max_multiplicity : 0.0;
				}
			}
			else if (k == 1)
			{
				if (m == 0)
					r->f64[0] = r->b[2] ? table_index_build_scan(r->p[0], r->p[1], r->p[2], r->b[0], r->b[1], f1a1_build_cb, r->p[3], r->p[4]) : table_index_build_range_scan(r->p[0], r->p[1], r->p[2], r->b[0], false, false, r->u32[0], r->u32[1], r->i32[2] == 0 ? f1a1_build_cb : r->i32[2] == 1 ? f1a1_price_cb : f1a1_sample_cb, r->p[3], r->p[4]);
				else if (m == 1)
				{
					TableScanDesc sc = table_beginscan_strat(r->p[0], r->p[1], 0, NULL, true, false);
					heap_setscanlimits(sc, r->u32[0], r->u32[1]);
					r->p[2] = sc;
				}
				else if (m == 2)
					table_relation_estimate_size(r->p[0], NULL, &r->u32[0], &r->f64[0], &r->f64[1]);
				else if (m == 3)
				{
					Buffer		buf = ReadBuffer(r->p[0], r->u32[0]);
					Page		pg;
					uint64		cnt = 0;
					LockBuffer(buf, BUFFER_LOCK_SHARE);
					pg = BufferGetPage(buf);
					for (OffsetNumber off = FirstOffsetNumber, last = PageGetMaxOffsetNumber(pg); off <= last; off++)
						cnt += ItemIdIsNormal(PageGetItemId(pg, off));
					UnlockReleaseBuffer(buf);
					r->u64[0] = cnt;
				}
				else if (m == 4)
					(r->b[0] ? pgstat_progress_parallel_incr_param(r->i32[2], r->i64[0]) : r->b[1] ? pgstat_progress_update_param(r->i32[2], r->i64[0]) : r->b[2] ? sift_build_heap_total(r->p[0]) : r->b[3] ? PushActiveSnapshot(GetLatestSnapshot()) : PopActiveSnapshot());
				else if (m == 5)
					r->p[1] = r->b[0] ? (void *) RegisterSnapshot(r->b[1] ? GetTransactionSnapshot() : GetLatestSnapshot()) : (UnregisterSnapshot(r->p[0]), NULL);
				else
					elog(r->b[0] ? LOG : DEBUG1, "%s", (const char *) r->p[0]);
			}
			else
			{
				if (m == 0)
				{
					Oid			ts[8];
					int			n;
					double		room = -1;
					PrepareTempTablespaces();
					n = GetTempTablespaces(ts, lengthof(ts));
					for (int i = 0; i < Max(n, 1); i++)
					{
						char		path[MAXPGPATH];
						char	   *sl;
						struct statvfs sv;
						TempTablespacePath(path, n > 0 ? ts[i] : InvalidOid);
						if (statvfs(path, &sv) != 0 && ((sl = strrchr(path, '/')) == NULL || (*sl = '\0', statvfs(path, &sv) != 0)))
							continue;
						room = room < 0 ? (double) sv.f_bavail * sv.f_frsize : Min(room, (double) sv.f_bavail * sv.f_frsize);
					}
					r->f64[0] = room;
					r->i32[2] = n;
					r->i32[3] = temp_file_limit;
				}
				else if (m == 1)
				{
					r->i32[2] = maintenance_work_mem;
					r->i32[3] = NBuffers;
					r->i32[4] = min_parallel_table_scan_size;
					r->b[0] = sift_col_journal_empty;
					r->u32[0] = sift_col_building;
					r->u64[0] = (uint64) MaxAllocSize;
					r->u64[1] = (uint64) offsetof(ColScanAcc, sum);
					r->p[0] = NULL;
				}
				else if (m == 2 && r->i32[2] <= 3)
					(r->i32[2] == 0 ? (void) (sift_col_building = r->u32[0]) : r->i32[2] == 1 ? (void) (f1a1_scan_acc = r->p[0], sift_cenc_scan_hook = r->p[0] ? f1a1_scan_add : NULL) : r->i32[2] == 2 ? sift_mem_init_sub(r->p[0], r->p[1], r->p[2], false, (Size) r->u64[0]) : sift_mem_assert_within(r->p[0]));
				else if (m == 2 && r->i32[2] == 4)
				{
					r->i64[0] = GetCurrentStatementStartTimestamp();
					r->p[0] = TopMemoryContext;
					/* check-complexity: allow mem-alloc-hot: a census or a budget check; the call is not per row */
					r->u64[0] = (uint64) MemoryContextMemAllocated(TopMemoryContext, true);
				}
				else if (m == 2)
				{
					MemoryContext c = r->p[0];
					r->p[1] = (void *) c->name;
					r->p[2] = c->firstchild;
					r->p[3] = c->nextchild;
					r->u64[0] = (uint64) MemoryContextMemAllocated(c, false);
				}
				else if (m == 3)
				{
					IndexInfo  *ii = r->p[0];
					r->b[0] = ii->ii_Concurrent;
					r->b[1] = ii->ii_Predicate != NIL;
					r->i32[2] = ii->ii_ParallelWorkers;
					if (r->b[2])
						ii->ii_ParallelWorkers = 0;
					if (r->b[3])
						ii->ii_BrokenHotChain = true;
				}
				else if (m == 4)
				{
					IndexBuildResult *res = palloc0(sizeof(IndexBuildResult));
					res->heap_tuples = r->f64[0];
					res->index_tuples = r->f64[1];
					r->p[0] = res;
				}
				else
				{
					Relation	h = r->p[0];
					r->i64[0] = h->pgstat_info == NULL ? 0 : h->pgstat_info->counts.blocks_fetched;
					r->b[0] = h->rd_tableam == GetHeapamTableAmRoutine();
					r->b[1] = h->rd_createSubid == InvalidSubTransactionId && h->rd_newRelfilelocatorSubid == InvalidSubTransactionId;
					r->f64[0] = h->rd_rel->reltuples;
					r->u32[0] = h->rd_locator.relNumber;
				}
			}
		}
		else if (op == 3)
		{
			if (k == 0)
			{
				if (m == 0)
				{
#ifdef SIFT_TESTING
					static const struct config_enum_entry opts[] = {{"auto", SIFT_BUILD_SOURCE_AUTO, false}, {"heap", SIFT_BUILD_SOURCE_HEAP, false}, {NULL, 0, false}};
					DefineCustomEnumVariable("sift.col_build_source", "Where CREATE INDEX and REINDEX of a sift_col index take their rows from: auto or heap.", "auto prices the paths and says its choice in a NOTICE; heap always scans the heap.", &sift_col_build_source, SIFT_BUILD_SOURCE_AUTO, opts, PGC_USERSET, 0, NULL, NULL, NULL);
#endif
				}
				else if (m == 1)
				{
					BufferAccessStrategy strat = r->b[0] ? GetAccessStrategy(BAS_BULKREAD) : NULL;
					r->p[2] = strat;
					r->p[3] = read_stream_begin_relation(READ_STREAM_MAINTENANCE, strat, r->p[0], MAIN_FORKNUM, r->b[1] ? f1a1_feed_next : f1a1_probe_next, r->p[1], (Size) r->u64[0]);
				}
				else if (m == 2)
				{
					void	   *pb = NULL;
					Buffer		buf = read_stream_next_buffer(r->p[0], r->b[0] ? &pb : NULL);
					r->i32[2] = buf;
					r->b[1] = BufferIsValid(buf);
					r->p[1] = pb;
					if (r->b[1])
						r->u32[0] = BufferGetBlockNumber(buf);
				}
				else if (m == 3)
				{
					if (r->b[0] || r->b[1])
						(r->b[0] ? ReleaseBuffer : UnlockReleaseBuffer)(r->i32[2]);
					else
					{
						read_stream_end(r->p[0]);
						if (r->p[1])
							FreeAccessStrategy(r->p[1]);
					}
				}
				else if (m == 4)
				{
					instr_time	t;
					INSTR_TIME_SET_CURRENT(t);
					r->u64[0] = (uint64) pgBufferUsage.shared_blks_read;
					r->f64[0] = INSTR_TIME_GET_MICROSEC(t);
					r->u64[1] = r->b[0] ? pg_prng_uint64_range(&pg_global_prng_state, r->u64[1], r->u64[2]) : 0;
				}
				else if (m == 5)
				{
					Buffer		buf = r->b[0] ? _bt_get_endpoint(r->p[0], 0, false) : ReadBufferExtended(r->p[0], MAIN_FORKNUM, r->u32[0], RBM_NORMAL, r->p[1]);
					if (!r->b[0])
						LockBuffer(buf, BUFFER_LOCK_SHARE);
					r->i32[2] = buf;
					r->b[1] = BufferIsValid(buf);
					if (r->b[1])
					{
						Page		pg = BufferGetPage(buf);
						BTPageOpaque opq = BTPageGetOpaque(pg);
						r->p[2] = pg;
						r->u32[1] = opq->btpo_next;
						r->b[2] = !P_IGNORE(opq) && P_ISLEAF(opq);
						r->u32[2] = P_FIRSTDATAKEY(opq);
						r->u32[3] = PageGetMaxOffsetNumber(pg);
					}
				}
				else if (m == 6)
				{
					ItemId		id = PageGetItemId(r->p[0], (OffsetNumber) r->u32[0]);
					r->b[0] = ItemIdIsDead(id);
					if (!r->b[0])
					{
						IndexTuple	itup = (IndexTuple) PageGetItem(r->p[0], id);
						r->p[1] = itup;
						r->b[1] = BTreeTupleIsPosting(itup);
						r->i32[2] = r->b[1] ? BTreeTupleGetNPosting(itup) : 1;
						r->u32[1] = r->b[1] ? 0 : ItemPointerGetBlockNumber(&itup->t_tid);
						if (r->b[2])
							r->u64[0] = (uint64) index_getattr(itup, 1, RelationGetDescr((Relation) r->p[2]), &r->b[3]);
					}
				}
				else if (m == 7)
					r->u32[0] = ItemPointerGetBlockNumber(BTreeTupleGetPostingN((IndexTuple) r->p[0], r->i32[2]));
				else
					r->p[1] = r->b[0] ? (void *) index_getprocinfo(r->p[0], 1, BTORDER_PROC) : r->b[1] ? (void *) GetAccessStrategy(BAS_BULKREAD) : (FreeAccessStrategy(r->p[0]), NULL);
			}
			else if (k == 1)
			{
				if (m == 0)
				{
					ItemPointerData hit;
					HeapTupleData ht;
					Buffer		buf = r->i32[2];
					ItemPointerSet(&hit, r->u32[0], (OffsetNumber) r->u32[1]);
					LockBuffer(buf, BUFFER_LOCK_SHARE);
					r->b[0] = heap_hot_search_buffer(&hit, r->p[0], buf, r->p[1], &ht, NULL, true);
					LockBuffer(buf, BUFFER_LOCK_UNLOCK);
					if (r->b[0])
					{
						IncrBufferRefCount(buf);
						ExecStorePinnedBufferHeapTuple(&ht, r->p[2], buf);
						FormIndexDatum(r->p[3], r->p[2], r->p[4], r->p[5], r->p[6]);
					}
				}
				else if (m == 1)
				{
					if (r->i32[2] == 0)
					{
						EState	   *es = CreateExecutorState();
						ExprContext *ec = GetPerTupleExprContext(es);
						ec->ecxt_scantuple = r->p[0];
						r->p[1] = es;
						r->p[2] = ec;
					}
					else if (r->i32[2] == 4)
						CHECK_FOR_INTERRUPTS();
					else
						(r->i32[2] == 1 ? ResetExprContext((ExprContext *) r->p[0]) : r->i32[2] == 2 ? FreeExecutorState(r->p[0]) : (void) ExecClearTuple(r->p[0]));
				}
				else if (m == 2)
				{
					char	   *p = r->p[0];
					bool		isn = false;
					if (r->i32[2] == 0)
						r->u64[1] = (uint64) datumEstimateSpace((Datum) r->u64[0], false, r->b[0], (int16) r->i32[3]);
					else if (r->i32[2] == 1)
						datumSerialize((Datum) r->u64[0], false, r->b[0], (int16) r->i32[3], &p);
					else
						r->u64[0] = (uint64) datumRestore(&p, &isn);
					r->p[0] = p;
				}
				else if (m == 3)
				{
					Relation	bt = r->p[0];
					r->u32[1] = r->u32[0] != InvalidOid ? getBaseType(r->u32[0]) : InvalidOid;
					r->u32[2] = (r->b[0] && r->u32[1] != InvalidOid) ? GetDefaultOpClass(r->u32[1], BTREE_AM_OID) : InvalidOid;
					if (bt != NULL)
					{
						Form_pg_index ix = bt->rd_index;
						r->b[1] = bt->rd_rel->relam == BTREE_AM_OID;
						r->i32[2] = ix->indkey.values[0];
						r->i32[3] = bt->rd_indoption[0];
						r->u32[3] = bt->rd_opfamily[0];
						r->b[2] = ix->indisvalid && ix->indisready && ix->indislive && RelationGetIndexPredicate(bt) == NIL && (!ix->indcheckxmin || TransactionIdPrecedes(HeapTupleHeaderGetXmin(bt->rd_indextuple->t_data), TransactionXmin));
					}
				}
				else if (m == 4)
				{
					ScanKeyData keys[2];
					int			nk = 0;
					Relation	bt = r->p[1];
					Oid			tp = bt->rd_opcintype[0];
					if (r->b[0])
						ScanKeyEntryInitialize(&keys[nk++], SK_ISNULL | SK_SEARCHNULL, 1, BTEqualStrategyNumber, InvalidOid, InvalidOid, InvalidOid, (Datum) 0);
					if (r->b[1])
						ScanKeyInit(&keys[nk++], 1, BTGreaterEqualStrategyNumber, get_opcode(get_opfamily_member(bt->rd_opfamily[0], tp, tp, BTGreaterEqualStrategyNumber)), (Datum) r->u64[0]);
					if (r->b[2])
						ScanKeyInit(&keys[nk++], 1, BTLessStrategyNumber, get_opcode(get_opfamily_member(bt->rd_opfamily[0], tp, tp, BTLessStrategyNumber)), (Datum) r->u64[1]);
					r->p[3] = sift_index_beginscan(r->p[0], bt, r->p[2], nk);
					index_rescan(r->p[3], keys, nk, NULL, 0);
				}
				else if (m == 5)
				{
					Relation	idx = r->p[0];
					if (r->i32[2] == 0)
					{
						r->b[0] = ReindexIsProcessingIndex(RelationGetRelid(idx));
						if (r->b[1])
						{
							Relation	cr = table_open(RelationRelationId, AccessShareLock);
							ScanKeyData sk;
							SysScanDesc sc;
							HeapTuple	tp;
							ScanKeyInit(&sk, Anum_pg_class_oid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationGetRelid(idx)));
							sc = systable_beginscan(cr, ClassOidIndexId, true, SnapshotAny, 1, &sk);
							while (HeapTupleIsValid(tp = systable_getnext(sc)))
							{
								Form_pg_class f = (Form_pg_class) GETSTRUCT(tp);
								(void) sift_rs_f1a1_cb(14, r->p[1], (void *) (uintptr_t) f->relfilenode, (void *) (uintptr_t) f->reltablespace, (void *) (uintptr_t) sift_key_from_tid(&tp->t_self), sift_key_from_tid(&tp->t_data->t_ctid));
							}
							systable_endscan(sc);
							table_close(cr, AccessShareLock);
						}
						r->u32[0] = MyDatabaseTableSpace;
						r->u32[1] = MyDatabaseId;
					}
					else if (r->i32[2] == 1)
						r->p[1] = sift_col_rel_file_view(idx, &(RelFileLocator) {.spcOid = r->u32[0], .dbOid = r->u32[1], .relNumber = r->u32[2]});
					else if (r->i32[2] == 2)
						sift_col_rel_file_view_close(idx);
					else
					{
						SiftMetaPeek pk = sift_meta_peek_format(idx);
						r->i32[3] = (int32) pk.status;
						r->u32[0] = pk.major;
					}
				}
				else
					sift_seg_set_xstamp(r->p[0], (SiftXStamp) {r->u32[0], InvalidTransactionId, 0});
			}
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
