/*
 * host_pg/agg_exec_pg_core_a.c - thin PG C-API leaf primitives for Wave-32 Slice 5A.
 * Every throwing PG C-API call is guarded by SIFT_HOST_TRY / SIFT_HOST_CATCH.
 */
#include "postgres.h"
#include "access/detoast.h"
#include "access/hash.h"
#include "access/table.h"
#include "catalog/index.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_proc.h"
#include "datatype/timestamp.h"
#include "executor/instrument.h"
#include "executor/nodeIndexscan.h"
#include "libpq/pqformat.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "parser/parse_oper.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "storage/lmgr.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/ruleutils.h"
#include "utils/selfuncs.h"
#include "utils/sortsupport.h"
#include "utils/syscache.h"
#include "utils/timestamp.h"
#include "utils/typcache.h"
#include "agg/call_raises.h"
#include "agg/cscan.h"
#include "agg/dim_cache.h"
#include "agg/exec/int.h"
#include "agg/expr/num.h"
#include "agg/fifo.h"
#include "agg/first/first.h"
#include "agg/first/node.h"
#include "agg/fuse/keys.h"
#include "agg/fuse/safety_int.h"
#include "agg/gen/sort.h"
#include "agg/group/compact.h"
#include "agg/int_bounds.h"
#include "agg/join/batch_pipe.h"
#include "agg/lateral_plan.h"
#include "agg/order/bsort.h"
#include "agg/order/cut.h"
#include "agg/osa/osa.h"
#include "agg/part_prune.h"
#include "agg/pg_exec.h"
#include "agg/plan/ast.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/plan/rows.h"
#include "agg/qual/pg.h"
#include "agg/qual/qual.h"
#include "agg/scope/marker.h"
#include "agg/scope/route.h"
#include "agg/session.h"
#include "agg/sort_raises.h"
#include "agg/star/first_row.h"
#include "agg/stats.h"
#include "agg/two/two.h"
#include "agg/unique_key.h"
#ifdef SIFT_VULKAN
#include "agg/vk/spv.h"
#endif
#include "agg/win/window.h"
#include "col/am/conn_route.h"
#include "core/catmemo.h"
#include "core/explain.h"
#include "core/int_key.h"
#include "core/maint/pacer.h"
#include "core/shm/dhash.h"
#include "host_pg/plan_bridge.h"

typedef struct CoreAArgs
{
	void	   *p[8];
	uint64		u[6];
	int64		i[4];
	uint32		w[6];
	int32		s[4];
	double		f[4];
	bool		b[6];
} CoreAArgs;
typedef struct KeyedDimShm
{
	dsa_handle	area_handle;
	int			tranche;
	pg_atomic_uint64 next_gen, expr_epoch, type_epoch, scope_tick;
	LWLock		scope_lock;
	uint64		scopes_raw[(64U * 8U * 144U) / sizeof(uint64)];
	SiftShmDHashCtrl probes;
} KeyedDimShm;
typedef struct KeyedProbe
{
	MinimalTuple key, row;
} KeyedProbe;
typedef struct FirstWrapState
{
	CustomScanState css;
	void	   *rs;
} FirstWrapState;

bool		sift_agg_defer_route_init = false;
static int	probed_dim_init_depth = 0;
static KeyedDimShm *keyed_shm_ctrl = NULL;
static SiftShmDHashLocal keyed_probes_loc;
static SiftCatMemo proc_memo_ring = SIFT_CATMEMO_SYSCACHES(PROCOID);

extern void sift_ca_agg_begin(CustomScanState *n, EState *e, int f);
extern TupleTableSlot *sift_ca_agg_exec(CustomScanState *n);
extern void sift_ca_agg_end(CustomScanState *n);
extern void sift_ca_agg_rescan(CustomScanState *n);
extern Size sift_ca_agg_par_estimate(CustomScanState *n, ParallelContext *p);
extern TupleTableSlot *sift_ca_agg_next(ScanState *s);
extern bool sift_ca_agg_batch_next(void *c, SiftPipeBatch *o);
extern bool sift_ca_agg_group_next(void *a, TupleTableSlot *s);
extern Plan *sift_ca_first_plan_path(PlannerInfo *r, RelOptInfo *l, CustomPath *b, List *t, List *c, List *p);
extern void sift_ca_first_begin(CustomScanState *n, EState *e, int f);
extern TupleTableSlot *sift_ca_first_exec(CustomScanState *n);
extern TupleTableSlot *sift_ca_first_next(ScanState *s);
extern void sift_ca_first_end(CustomScanState *n);
extern void sift_ca_first_rescan(CustomScanState *n);
extern void sift_ca_first_explain(CustomScanState *n, List *a, ExplainState *e);
extern void sift_ca_shape_merge(const SiftRadixShape *sh, SiftAggSlot64 *d, uint8 *de, const SiftAggSlot64 *s, const uint8 *se);
extern void sift_ca_osa_hold_pair(void *a, uint32 sid, Datum v, int64 cnt);
extern const uint32_t *sift_vk_spv_shader(int idx, size_t *bytes_out);
extern SiftStatus sift_ca_op(uint32 op, CoreAArgs *a, SiftErrBuf *err);

static bool ca_recheck(ScanState *s, TupleTableSlot *t) { return true; }
static void ca_shape_init(const SiftRadixShape *sh, SiftAggSlot64 *s, uint8 *e) {}

static const CustomExecMethods agg_exec_methods = {
	.CustomName = "Sift Aggregate", .BeginCustomScan = sift_ca_agg_begin, .ExecCustomScan = sift_ca_agg_exec,
	.EndCustomScan = sift_ca_agg_end, .ReScanCustomScan = sift_ca_agg_rescan, .ExplainCustomScan = exec_agg_explain,
	.EstimateDSMCustomScan = sift_ca_agg_par_estimate, .InitializeDSMCustomScan = exec_agg_par_initialize,
	.ReInitializeDSMCustomScan = exec_agg_par_reinitialize, .InitializeWorkerCustomScan = exec_agg_par_worker,
	.ShutdownCustomScan = exec_agg_shutdown,
};
SIFT_CSCAN_CREATE_STATE(agg_create_state, SiftAggState, agg_exec_methods, NULL)
const CustomScanMethods sift_agg_plan_methods = {"Sift Aggregate", agg_create_state};
const CustomScanMethods sift_agg_ordered_plan_methods = {"Sift Ordered Scan", agg_create_state};
static const CustomExecMethods first_exec_methods = {
	.CustomName = "Sift Distinct On", .BeginCustomScan = sift_ca_first_begin, .ExecCustomScan = sift_ca_first_exec,
	.EndCustomScan = sift_ca_first_end, .ReScanCustomScan = sift_ca_first_rescan, .ExplainCustomScan = sift_ca_first_explain,
};
SIFT_CSCAN_CREATE_STATE(first_create_state, FirstWrapState, first_exec_methods, &TTSOpsMinimalTuple)
const CustomScanMethods sift_agg_first_plan_methods = {"Sift Distinct On", first_create_state};
const CustomPathMethods sift_agg_first_path_methods = {"Sift Distinct On", sift_ca_first_plan_path, NULL};

const uint32_t *
sift_vk_spv_shader(int idx, size_t *bytes_out)
{
#ifdef SIFT_VULKAN
	static const uint32_t *codes[11] = {sift_vk_spv_lz4, sift_vk_spv_decode, sift_vk_spv_ungrouped, sift_vk_spv_dense, sift_vk_spv_hash, sift_vk_spv_ht_compact, sift_vk_spv_ht_topk, sift_vk_spv_topn, sift_vk_spv_fast_ungrouped, sift_vk_spv_fast_dense, sift_vk_spv_fast_hash};
	static const size_t szs[11] = {sizeof(sift_vk_spv_lz4), sizeof(sift_vk_spv_decode), sizeof(sift_vk_spv_ungrouped), sizeof(sift_vk_spv_dense), sizeof(sift_vk_spv_hash), sizeof(sift_vk_spv_ht_compact), sizeof(sift_vk_spv_ht_topk), sizeof(sift_vk_spv_topn), sizeof(sift_vk_spv_fast_ungrouped), sizeof(sift_vk_spv_fast_dense), sizeof(sift_vk_spv_fast_hash)};
	if (idx >= 0 && idx < 11)
		return (bytes_out ? (void) (*bytes_out = szs[idx]) : (void) 0), codes[idx];
#endif
	(void) idx;
	return (bytes_out ? (void) (*bytes_out = 0) : (void) 0), (const uint32_t *) NULL;
}

static Node *
ca_mut_m(Node *n, CoreAArgs *c)
{
	if (!n)
		return NULL;
	if ((c->w[0] == 0 && IsA(n, Var)) || (c->w[0] == 1 && IsA(n, Var) && ((Var *) n)->varno == INDEX_VAR))
	{
		Var		   *v = copyObject((Var *) n);
		if (c->w[0] == 0 && v->varlevelsup == 0 && v->varno == c->w[1])
			v->varno = v->varnosyn = 1;
		else if (c->w[0] == 1)
			v->varno = v->varnosyn = 1, v->varattnosyn = v->varattno = c->p[0] ? ((Relation) c->p[0])->rd_index->indkey.values[v->varattno - 1] : v->varattno;
		return (Node *) v;
	}
	if ((c->w[0] == 1 && IsA(n, Param)) || (c->w[0] == 2 && IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXEC))
	{
		Param	   *p = copyObject((Param *) n);
		return p->paramkind = PARAM_EXTERN, p->paramid += c->w[0] == 2, (Node *) p;
	}
	if (c->w[0] == 2 && IsA(n, PlaceHolderVar))
		return ca_mut_m((Node *) ((PlaceHolderVar *) n)->phexpr, c);
	if (c->w[0] == 3 && (IsA(n, IntList) || IsA(n, OidList) || IsA(n, XidList)))
		return copyObject(n);
	if (c->w[0] == 3 && IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXTERN)
	{
		const Param *p = (const Param *) n;
		Datum		val;
		bool		isnull, byval;
		int16		tl;
		if (!sift_agg_param_value((ParamListInfo) c->p[0], p, &val, &isnull))
			return copyObject(n);
		get_typlenbyval(p->paramtype, &tl, &byval);
		return (Node *) makeConst(p->paramtype, p->paramtypmod, p->paramcollid, tl, isnull ? (Datum) 0 : datumCopy(val, byval, tl), isnull, byval);
	}
	return expression_tree_mutator(n, ca_mut_m, c);
}

static bool
ca_ps_walk_w(PlanState *ps, CoreAArgs *c)
{
	const Plan *pl = ps->plan;
	if (c->w[0] == 0)
		return ((IsA(pl, SeqScan) || IsA(pl, IndexScan) || IsA(pl, IndexOnlyScan) || IsA(pl, BitmapHeapScan) || IsA(pl, CustomScan) || IsA(pl, FunctionScan) || IsA(pl, SubqueryScan)) && ((Scan *) pl)->scanrelid > 0 ? (void) (c->p[0] = bms_add_member((Bitmapset *) c->p[0], ((Scan *) pl)->scanrelid)) : (void) 0), !IsA(pl, SubqueryScan) && planstate_tree_walker(ps, ca_ps_walk_w, c);
	if (c->w[0] == 1 && IsA(pl, Limit) && ps->instrument)
		return InstrEndLoop(ps->instrument), c->u[0] += (uint64) ps->instrument->nloops, true;
	return c->w[0] == 1 ? planstate_tree_walker(ps, ca_ps_walk_w, c) : ((c->p[0] = lappend((List *) c->p[0], ps)), false);
}

static void
ca_dk_shm_init(SIFT_DSM_INIT_ARGS)
{
	KeyedDimShm *s = (KeyedDimShm *) TYPEALIGN(PG_CACHE_LINE_SIZE, ptr);
	memset(s, 0, sizeof(*s)), s->area_handle = DSA_HANDLE_INVALID, s->tranche = sift_tranche_new("SiftKeyedDim"), pg_atomic_init_u64(&s->expr_epoch, 1), pg_atomic_init_u64(&s->type_epoch, 1), LWLockInitialize(&s->scope_lock, s->tranche), sift_shm_dhash_ctrl_init(&s->probes, s->tranche, 32U, 520U);
}
static uint32 ca_dk_hash(const void *k, Size sz) { return hash_bytes((const unsigned char *) *(MinimalTuple const *) k, (*(MinimalTuple const *) k)->t_len); }
static int ca_dk_cmp(const void *a, const void *b, Size sz)
{
	const MinimalTuple l = *(MinimalTuple const *) a, r = *(MinimalTuple const *) b;
	return l->t_len != r->t_len || memcmp(l, r, l->t_len) != 0;
}
static MinimalTuple
ca_flat_tup(TupleTableSlot *s)
{
	TupleDesc	d = s->tts_tupleDescriptor;
	Datum	   *v = palloc_array(Datum, d->natts);
	for (int i = 0; i < d->natts; i++)
		v[i] = !s->tts_isnull[i] && TupleDescAttr(d, i)->attlen == -1 ? PointerGetDatum(PG_DETOAST_DATUM(s->tts_values[i])) : s->tts_values[i];
	return sift_form_minimal_tuple(d, v, s->tts_isnull);
}

static void
ca_op_a(uint32 op, CoreAArgs *a)
{
	if (op == 1)
		a->u[0] = a->b[0] ? (uint64) PointerGetDatum(cstring_to_text_with_len((const char *) a->p[0], a->w[0])) : (uint64) sift_agg_scaled_numeric((SiftI128) {.lo = a->u[0], .hi = a->i[0]}, a->s[0]);
	else if (op == 2)
	{
		char		buf[(4 + 21) * sizeof(uint16)];
		StringInfoData w = {.data = buf, .maxlen = sizeof(buf)};
		for (int i = 0; i < 4 + a->s[0]; i++)
			pq_writeint16(&w, i < 4 ? (int16) a->w[i] : (int16) ((const uint16 *) a->p[0])[a->s[0] - 1 - (i - 4)]);
		a->u[0] = (uint64) DirectFunctionCall3(numeric_recv, PointerGetDatum(&w), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
	}
	else if (op == 3)
		a->u[0] = a->w[0] == 0 ? (uint64) datumCopy((Datum) a->u[0], a->b[0], (int16) a->s[0]) : a->w[0] == 1 ? (uint64) toast_raw_datum_size((Datum) a->u[0]) : a->w[0] == 2 ? (uint64) datumGetSize((Datum) a->u[0], a->b[0], (int16) a->s[0]) : a->w[0] == 3 ? (uint64) hash_combine(murmurhash32(a->w[1]), datum_image_hash((Datum) a->u[0], a->b[0], (int16) a->s[0])) : (uint64) datum_image_eq((Datum) a->u[0], (Datum) a->u[1], a->b[0], (int16) a->s[0]);
	else if (op == 4)
	{
		const text *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer((Datum) a->u[0]));
		*a = (CoreAArgs) {.p = {VARDATA_ANY(t)}, .w = {VARSIZE_ANY_EXHDR(t)}};
	}
	else if (op == 5)
	{
		bool		n = false;
		uint32		len = a->w[0] == 2 ? (uint32) datumEstimateSpace((Datum) a->u[0], false, a->b[0], (int16) a->s[0]) : 0;
		char	   *buf = a->w[0] == 2 ? palloc(len) : NULL;
		char	   *at = a->w[0] == 0 ? (char *) sift_hbytes_room((SiftHugeBytes *) a->p[0], datumEstimateSpace((Datum) a->u[0], false, a->b[0], (int16) a->s[0])) : a->w[0] == 2 ? buf : (char *) a->p[0];
		if (a->w[0] != 1)
			datumSerialize((Datum) a->u[0], false, a->b[0], (int16) a->s[0], &at);
		a->w[0] == 0 ? (void) (((SiftHugeBytes *) a->p[0])->len = (Size) (at - (char *) ((SiftHugeBytes *) a->p[0])->buf)) : a->w[0] == 2 ? (void) (*a = (CoreAArgs) {.p = {buf}, .w = {len}}) : (void) (a->u[0] = (uint64) datumRestore(&at, &n), a->p[0] = at);
	}
	else if (op == 6)
		a->p[1] = a->w[0] == 0 ? (void *) sift_mem_allocset_create((MemoryContext) a->p[0], (const char *) a->p[2]) : a->w[0] == 1 ? MemoryContextAllocAligned((MemoryContext) a->p[0], (Size) a->u[0], (Size) a->u[1], 0) : a->w[0] == 2 ? MemoryContextAllocExtended((MemoryContext) a->p[0], (Size) a->u[0], MCXT_ALLOC_HUGE | (a->b[0] ? MCXT_ALLOC_ZERO : 0)) : a->w[0] == 3 ? (void *) sift_mem_allocset_exact_create((MemoryContext) a->p[0], (const char *) a->p[2]) : a->w[0] == 5 ? (void *) AllocSetContextCreateInternal((MemoryContext) a->p[0], (const char *) a->p[2], ALLOCSET_SMALL_SIZES) : a->p[0] ? (void *) sift_cache_create_context_in((MemoryContext) a->p[0], (const char *) a->p[2]) : (void *) sift_cache_create_context((const char *) a->p[2]);
	else if (op == 7)
	{
		TypeCacheEntry *te = lookup_type_cache(a->w[0], TYPECACHE_HASH_PROC_FINFO | TYPECACHE_EQ_OPR_FINFO | TYPECACHE_CMP_PROC_FINFO | TYPECACHE_LT_OPR | TYPECACHE_GT_OPR);
		if (a->p[0])
			fmgr_info_copy(&((FmgrInfo *) a->p[0])[0], &te->hash_proc_finfo, (MemoryContext) a->p[1]), fmgr_info_copy(&((FmgrInfo *) a->p[0])[1], &te->eq_opr_finfo, (MemoryContext) a->p[1]), OidIsValid(te->cmp_proc) ? fmgr_info_copy(&((FmgrInfo *) a->p[0])[2], &te->cmp_proc_finfo, (MemoryContext) a->p[1]) : (void) 0;
		*a = (CoreAArgs) {.u = {sizeof(FmgrInfo)}, .w = {0, te->eq_opr, te->lt_opr, te->gt_opr}, .s = {te->typlen}, .b = {OidIsValid(te->eq_opr), OidIsValid(te->hash_proc), te->typbyval}};
	}
	else if (op == 8)
		a->w[2] = a->w[0] == 0 ? DatumGetUInt32(FunctionCall1Coll((FmgrInfo *) a->p[0], a->w[1], (Datum) a->u[0])) : DatumGetBool(FunctionCall2Coll((FmgrInfo *) a->p[0], a->w[1], (Datum) a->u[0], (Datum) a->u[1]));
	else if (op == 9)
	{
		if (a->w[0] == 0)
		{
			SortSupportData *ss = MemoryContextAllocZero((MemoryContext) a->p[0], sizeof(SortSupportData));
			*ss = (SortSupportData) {.ssup_cxt = (MemoryContext) a->p[0], .ssup_collation = a->w[1]};
			PrepareSortSupportFromOrderingOp(a->w[2], ss);
			a->p[1] = ss;
		}
		else if (a->w[0] == 2)
		{
			int			fn = 0;
			off_t		off = 0;
			BufFileTell((BufFile *) a->p[0], &fn, &off);
			*a = (CoreAArgs) {.s = {fn}, .i = {(int64) off}};
		}
		else if (a->w[0] == 1 || a->w[0] == 3)
			a->w[0] == 1 ? (void) (a->s[0] = ApplySortComparator((Datum) a->u[0], false, (Datum) a->u[1], false, (SortSupport) a->p[0])) : (void) (a->u[0] = BufFileReadMaybeEOF((BufFile *) a->p[0], a->p[1], (size_t) a->u[0], a->b[0]));
		else if (BufFileSeekBlock((BufFile *) a->p[0], a->i[0]) != 0)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek a spill file of the groups"), errhint("Check the free space of the temporary tablespace.")));
	}
	else if (op == 11)
	{
		if (a->w[0] == 0 || a->w[0] == 6 || a->w[0] == 7 || a->w[0] == 8)
			a->w[0] == 0 ? (void) (a->p[1] = RelationGetIndexList((Relation) a->p[0])) : a->w[0] == 6 ? (void) (a->b[0] = equalTupleDescs((TupleDesc) a->p[0], (TupleDesc) a->p[1])) : a->w[0] == 7 ? (void) (a->u[0] = sift_catmemo_gen(&proc_memo_ring)) : (void) (*a = (CoreAArgs) {.s = {RELOID, PROCOID, OPEROID, TYPEOID}, .w = {0, 0, 0, GetUserId(), COLLOID}});
		else if (a->w[0] == 1 && ConditionalLockRelationOid(a->w[1], AccessShareLock))
		{
			Relation	ix = try_index_open(a->w[1], NoLock);
			ix ? index_close(ix, (a->b[0] = sift_jrnl_covers_rows((Relation) a->p[0], ix)) ? NoLock : AccessShareLock) : UnlockRelationOid(a->w[1], AccessShareLock);
		}
		else if (a->w[0] == 2)
		{
			Relation	h = (Relation) a->p[0];
			Oid			rid = RelationGetRelid(h);
			a->p[1] ? (void) (*(RelFileLocator *) a->p[1] = h->rd_locator) : (void) 0, a->p[2] ? (void) (*(TupleDesc *) a->p[2] = CreateTupleDescCopyConstr(RelationGetDescr(h))) : (void) 0, *a = (CoreAArgs) {.p = {NULL, NULL, NULL, RelationGetDescr(h)}, .w = {0, rid, GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(rid)), GetUserId()}, .b = {agg_relid_has_rls(rid)}};
		}
		else if (a->w[0] >= 3)
		{
			Relation	ix = index_open(a->w[1], NoLock);
			a->w[0] == 3 ? (void) (*(RelFileLocator *) a->p[0] = ix->rd_locator) : (void) 0, a->w[2] = a->w[0] == 3 ? GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(a->w[1])) : 0, a->b[0] = a->w[0] == 4 ? sift_jrnl_unchanged((Relation) a->p[0], ix, (const SiftConnStamp *) a->p[1], (Snapshot) a->p[2]) : a->w[0] == 5 && sift_jrnl_take((Relation) a->p[0], ix, (Snapshot) a->p[2], (SiftConnStamp *) a->p[1]) == SIFT_CONN_OK, index_close(ix, NoLock);
		}
	}
	else if (op == 12)
	{
		if (a->w[0] == 0)
		{
			bool		wn;
			if (!keyed_shm_ctrl)
			{
				void	   *raw = sift_dsm_try_warm("sift_keyed_dim_1", sizeof(KeyedDimShm) + PG_CACHE_LINE_SIZE, ca_dk_shm_init, true);
				if (!raw)
					return;
				keyed_shm_ctrl = (KeyedDimShm *) TYPEALIGN(PG_CACHE_LINE_SIZE, raw), sift_tranche_register(keyed_shm_ctrl->tranche, "SiftKeyedDim");
			}
			wn = !keyed_probes_loc.area;
			if (!sift_shm_dhash_attach(&keyed_probes_loc, &keyed_shm_ctrl->probes, a->b[0], "sift cache keyed dim probes"))
				return;
			wn ? (LWLockAcquire(&keyed_shm_ctrl->probes.dsa.lock, LW_EXCLUSIVE), keyed_shm_ctrl->area_handle = keyed_shm_ctrl->area_handle == DSA_HANDLE_INVALID ? keyed_shm_ctrl->probes.dsa.handle : keyed_shm_ctrl->area_handle, LWLockRelease(&keyed_shm_ctrl->probes.dsa.lock)) : (void) 0;
			a->b[1] = true;
		}
		else if (a->w[0] == 1)
			a->b[1] ? LWLockRelease(&keyed_shm_ctrl->scope_lock) : LWLockAcquire(&keyed_shm_ctrl->scope_lock, a->b[0] ? LW_EXCLUSIVE : LW_SHARED);
		else if (keyed_shm_ctrl && (a->w[0] == 2 || a->w[0] == 3 || a->w[0] == 5))
			a->w[0] == 2 ? (void) (a->u[0] = pg_atomic_read_u64(&keyed_shm_ctrl->expr_epoch), a->u[1] = pg_atomic_read_u64(&keyed_shm_ctrl->type_epoch)) : a->w[0] == 3 ? (void) (a->u[0] = pg_atomic_add_fetch_u64(&keyed_shm_ctrl->next_gen, 1), a->u[1] = pg_atomic_add_fetch_u64(&keyed_shm_ctrl->scope_tick, 1)) : (void) pg_atomic_fetch_add_u64(a->b[0] ? &keyed_shm_ctrl->expr_epoch : &keyed_shm_ctrl->type_epoch, 1);
		a->p[0] = keyed_shm_ctrl, a->p[1] = &keyed_probes_loc, a->p[2] = keyed_shm_ctrl ? (char *) keyed_shm_ctrl->scopes_raw + (size_t) a->w[1] * (8U * 144U) : NULL, a->b[2] = keyed_shm_ctrl && keyed_probes_loc.area, a->u[2] = a->b[2] && a->w[0] == 4 ? dsa_get_total_size(keyed_probes_loc.area) : 0;
	}
	else if (op == 13)
	{
		HeapTuple	t = SearchSysCache1(PROCOID, ObjectIdGetDatum(a->w[1]));
		Form_pg_proc p = (Form_pg_proc) GETSTRUCT(t);
		char	   *src = TextDatumGetCString(SysCacheGetAttrNotNull(PROCOID, t, Anum_pg_proc_prosrc));
		bool		r = a->b[2] && agg_builtin_call_raises_queries(NameStr(p->proname), src, (List *) a->p[0], a->w[3], a->w[4], (Node *) a->p[1], (List *) a->p[2], (List *) a->p[3], a->b[4]);
		*a = (CoreAArgs) {.p = {a->b[2] ? NULL : pstrdup(NameStr(p->proname)), a->b[2] ? NULL : src}, .w = {0, 0, p->prorettype}, .s = {(int32) p->provolatile}, .b = {p->proretset, p->provolatile == PROVOLATILE_VOLATILE && agg_volatile_call_quiet(src, NIL), false, r}}, a->p[1] ? (void) 0 : pfree(src), ReleaseSysCache(t);
	}
	else if (op == 14)
		a->b[0] = a->s[0] == 0 ? agg_unplanned_const_call(a->w[1], (List *) a->p[0]) : a->s[0] == 1 ? agg_type_user_range(a->w[1]) : agg_type_user_compared(a->w[1]);
	else if (op == 15)
	{
		HeapTuple	ct = SearchSysCache1(RELOID, ObjectIdGetDatum(a->w[1])), it;
		bool		ne, np;
		Oid			am;
		if (!HeapTupleIsValid(ct))
			return;
		am = ((Form_pg_class) GETSTRUCT(ct))->relam, ReleaseSysCache(ct), it = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(a->w[1]));
		if (!HeapTupleIsValid(it))
			return;
		(void) SysCacheGetAttr(INDEXRELID, it, Anum_pg_index_indexprs, &ne), (void) SysCacheGetAttr(INDEXRELID, it, Anum_pg_index_indpred, &np);
		if (a->p[0])
		{
			oidvector  *ic = (oidvector *) DatumGetPointer(SysCacheGetAttrNotNull(INDEXRELID, it, Anum_pg_index_indclass));
			memcpy(a->p[0], ic->values, (size_t) (a->s[2] = Min(ic->dim1, a->s[2])) * sizeof(Oid));
		}
		*a = (CoreAArgs) {.w = {0, 0, am}, .s = {((Form_pg_index) GETSTRUCT(it))->indnkeyatts, ((Form_pg_index) GETSTRUCT(it))->indnatts, a->s[2]}, .b = {true, !ne, !np, a->b[4] && sift_agg_rel_owned(a->w[1], false)}}, ReleaseSysCache(it);
	}
	else if (op == 16)
	{
		HeapTuple	at = SearchSysCache2(ATTNUM, ObjectIdGetDatum(a->w[1]), Int16GetDatum(a->s[0]));
		Form_pg_attribute fa = HeapTupleIsValid(at) ? (Form_pg_attribute) GETSTRUCT(at) : NULL;
		a->b[0] = !fa || fa->attisdropped || !OidIsValid(fa->atttypid) || agg_type_user_compared(fa->atttypid), fa ? ReleaseSysCache(at) : (void) 0;
	}
	else if (op == 17)
	{
		Oid			h = a->w[1], opf, opc, lhs, rhs;
		AttrNumber	att = (AttrNumber) a->s[0];
		SiftCmpStrategy cmp = 0;
		if (a->w[0] == 0)
		{
			if (!a->b[0])
			{
				Relation	ix = index_open(h, AccessShareLock);
				h = ix->rd_index->indrelid, att = ix->rd_index->indkey.values[att - 1], index_close(ix, AccessShareLock);
			}
			a->p[0] = att > 0 ? get_attname(h, att, false) : NULL, a->p[1] = a->p[0] && a->b[1] ? (void *) quote_identifier((const char *) a->p[0]) : NULL;
		}
		else
			OidIsValid(a->w[2]) ? get_ordering_op_properties(a->w[2], &opf, &opc, &cmp) : (void) 0, *a = (CoreAArgs) {.p = {OidIsValid(a->w[3]) ? generate_collation_name(a->w[3]) : OidIsValid(h) ? get_rel_name(h) : NULL, OidIsValid(a->w[4]) ? get_func_name(a->w[4]) : NULL, OidIsValid(a->w[2]) ? get_opname(a->w[2]) : NULL}, .w = {0, OidIsValid(a->w[2]) ? get_opcode(a->w[2]) : InvalidOid, OidIsValid(a->w[4]) ? get_func_namespace(a->w[4]) : InvalidOid, 0, OidIsValid(a->w[5]) ? IndexGetRelation(a->w[5], false) : InvalidOid}, .b = {OidIsValid(a->w[2]) && cmp == SIFT_CMP_GT, OidIsValid(h) && get_op_hash_functions(h, &lhs, &rhs), OidIsValid(a->w[3]) && get_collation_isdeterministic(a->w[3])}};
	}
	else if (op == 18)
	{
		if (a->w[0] == 0)
			*a = (CoreAArgs) {.u = {sift_hash_budget(), sift_work_budget(), get_hash_memory_limit(), sift_stat_v[SIFT_STAT_DICT_SHARED_HITS], sift_stat_v[SIFT_STAT_DICT_SHARED_MISSES], (uint64) GetCurrentTimestamp()}, .s = {work_mem, BLCKSZ}, .f = {cpu_operator_cost, cpu_tuple_cost, seq_page_cost, random_page_cost}, .b = {sift_enable_agg, sift_enable_dim_cache, parallel_leader_participation, IsParallelWorker(), sift_agg_defer_route_init}};
		else if (a->w[0] == 1)
		{
			TimestampTz t0 = 0;
			a->b[0] = a->b[1] ? (sift_pacer_record_foreground(GetCurrentTimestamp() - (TimestampTz) a->i[0]), true) : sift_pacer_fg_sample_begin(&t0), a->i[0] = (int64) t0;
		}
		else if (a->w[0] == 2)
		{
			static const SiftStat ids[13] = {SIFT_STAT_GROUP_SPILLS, SIFT_STAT_SCANS, SIFT_STAT_WORKERS, SIFT_STAT_UNITS, SIFT_STAT_UNITS_PREAGG, SIFT_STAT_UNITS_PRUNED_ZONE, SIFT_STAT_UNITS_PRUNED_SET, SIFT_STAT_UNITS_PRUNED_SEARCH, SIFT_STAT_ROWS_DECODED, SIFT_STAT_ROWS_VETTED, SIFT_STAT_ROWS_DIRTY, SIFT_STAT_LOOKUP_HITS, SIFT_STAT_LOOKUP_MISSES};
			for (int i = 0; i < 13; i++)
				sift_stat_add(ids[i], ((const int64 *) a->p[0])[i]);
		}
		else
			sift_phase_visit(a->s[0] == 0 ? sift_resource_id(agg_parallel_distinct, agg_group_scan_sink_visits, count) : a->s[0] == 1 ? sift_resource_id(agg_group_spill_replay, index_page_read_visits, count) : sift_resource_id(agg_group_spill_replay, index_page_write_visits, count));
	}
}

static void
ca_op_b(uint32 op, CoreAArgs *a)
{
	if (op == 20)
	{
		ExplainState *es = (ExplainState *) a->p[0];
		a->w[0] == 0 ? (a->b[1] ? ExplainCloseGroup((const char *) a->p[1], (const char *) a->p[1], a->b[0], es) : ExplainOpenGroup((const char *) a->p[1], (const char *) a->p[1], a->b[0], es)) : a->w[0] == 1 ? ExplainPropertyText((const char *) a->p[1], (const char *) a->p[2], es) : a->w[0] == 2 ? (a->b[0] ? ExplainPropertyUInteger((const char *) a->p[1], (const char *) a->p[2], a->u[0], es) : ExplainPropertyInteger((const char *) a->p[1], (const char *) a->p[2], a->i[0], es)) : a->w[0] == 3 ? ExplainPropertyFloat((const char *) a->p[1], (const char *) a->p[2], a->f[0], a->s[0], es) : a->w[0] == 4 ? (a->b[0] ? ExplainPropertyListNested((const char *) a->p[1], (List *) a->p[2], es) : ExplainPropertyList((const char *) a->p[1], (List *) a->p[2], es)) : (void) (*a = (CoreAArgs) {.p = {NULL, es->deparse_cxt, es->rtable}, .b = {es->format == EXPLAIN_FORMAT_TEXT, es->verbose, es->analyze, sift_explain_wanted(es)}});
	}
	else if (op == 21)
	{
		if (a->w[0] == 0)
		{
			PlannerInfo *r = (PlannerInfo *) a->p[0];
			PlannedStmt st = {.type = T_PlannedStmt, .rtable = r->parse->rtable, .subplans = r->glob ? r->glob->subplans : NIL, .paramExecTypes = r->glob ? r->glob->paramExecTypes : NIL};
			CoreAArgs	m = {.w = {2}};
			a->p[2] = deparse_expression(ca_mut_m((Node *) a->p[1], &m), deparse_context_for_plan_tree(&st, select_rtable_names_for_explain(st.rtable, bms_add_range(NULL, 1, list_length(st.rtable)))), a->b[0], false);
		}
		else if (a->w[0] == 1)
			a->p[2] = a->b[0] ? (void *) set_deparse_context_plan(((ExplainState *) a->p[0])->deparse_cxt, ((CustomScanState *) a->p[1])->ss.ps.plan, (List *) a->p[2]) : (void *) deparse_context_for(a->p[0] ? RelationGetRelationName((Relation) a->p[0]) : get_rel_name(a->w[1]), a->p[0] ? RelationGetRelid((Relation) a->p[0]) : a->w[1]);
		else if (a->w[0] == 2)
		{
			CoreAArgs	m = {.w = {a->w[1], a->w[2]}, .p = {a->p[2]}};
			Node	   *n = a->b[1] ? ca_mut_m((Node *) a->p[0], &m) : (Node *) a->p[0];
			a->p[3] = a->b[2] ? (void *) n : a->b[3] ? (void *) nodeToString(n) : (void *) deparse_expression(n, (List *) a->p[1], a->b[0], false);
		}
		else if (a->w[0] == 3)
		{
			StringInfoData b;
			initStringInfo(&b);
			appendStringInfoString(&b, deparse_expression((Node *) a->p[0], (List *) a->p[1], true, false));
			sift_agg_cut_desc(&b, (const Aggref *) a->p[0]);
			a->p[2] = b.data;
		}
		else if (a->w[0] == 4)
			sift_agg_marker_explain((const SiftAggMarker *) a->p[0], a->w[1], (ExplainState *) a->p[2]), sift_agg_scope_route_explain((const SiftAggScopeRoute *) a->p[1], a->w[1], (ExplainState *) a->p[2]);
		else if (a->w[0] == 5)
		{
			const Var  *col = NULL;
			bool		loc = false;
			List	   *vs = a->b[0] ? NIL : pull_var_clause((Node *) a->p[0], 0);
			int64		st = a->b[0] ? sift_agg_bq_step((const Expr *) a->p[0]) : vs ? sift_agg_calendar_step((const Node *) a->p[0], ((const Var *) linitial(vs))->varno, &col, &loc) : 0;
			*a = (CoreAArgs) {.p = {NULL, vs ? linitial(vs) : NULL, st > 0 ? (void *) sift_agg_step_text(st) : NULL}, .i = {st}};
		}
		else if (a->w[0] == 6)
		{
			CoreAArgs	w = {.w = {a->w[1]}, .p = {a->p[1]}};
			(void) (a->w[1] == 2 ? planstate_tree_walker((PlanState *) a->p[0], ca_ps_walk_w, &w) : ca_ps_walk_w((PlanState *) a->p[0], &w));
			*a = (CoreAArgs) {.p = {NULL, NULL, w.p[0]}, .u = {w.u[0]}};
		}
		else if (a->w[0] == 7)
		{
			const RangeTblEntry *rte = rt_fetch(a->s[0], ((ExplainState *) a->p[1])->rtable);
			*a = (CoreAArgs) {.p = {NULL, NULL, rte->eref->aliasname}, .w = {0, (uint32) rte->rtekind}};
		}
		else
		{
			SiftLookupReads r = {0};
			sift_lookup_reads((PlanState *) a->p[0], &r);
			*a = (CoreAArgs) {.u = {r.read, r.loaded, r.index_scans, r.probes}};
		}
	}
	else if (op == 22)
	{
		if (a->w[0] == 0)
		{
			ParamListInfo pl = (ParamListInfo) a->p[0];
			const Param *p = (const Param *) a->p[1];
			ParamExternData ws;
			const ParamExternData *prm = (pl && p->paramkind == PARAM_EXTERN && p->paramid >= 1 && p->paramid <= pl->numParams) ? (pl->paramFetch ? pl->paramFetch(pl, p->paramid, false, &ws) : &pl->params[p->paramid - 1]) : NULL;
			bool		ok = prm && prm->ptype == p->paramtype;
			*a = (CoreAArgs) {.u = {ok ? (uint64) prm->value : 0}, .b = {ok, ok && prm->isnull}};
		}
		else if (a->w[0] == 3)
		{
			const int64 *vals = NULL;
			int			n = 0;
			bool		ok = sift_agg_array_ints(CurrentMemoryContext, (const Node *) a->p[0], a->w[1], (ParamListInfo) a->p[1], a->p[2] ? ((SiftAggInput *) a->p[2])->estate : NULL, false, &vals, &n);
			*a = (CoreAArgs) {.p = {NULL, NULL, NULL, (void *) vals}, .s = {n}, .b = {ok}};
		}
		else if (a->w[0] == 1 || a->w[0] == 2 || a->w[0] == 4)
			a->w[0] == 1 ? (void) (a->i[0] = sift_int_key(a->w[1], (Datum) a->u[0])) : a->w[0] == 2 ? (void) (a->s[0] = sift_agg_input_add_var((SiftAggInput *) a->p[0], (const Var *) a->p[1]), a->s[1] = a->s[0] >= 0 ? ((SiftAggInput *) a->p[0])->col[a->s[0]].scale : 0) : (void) (a->b[0] = sift_agg_periodic_ranges((MemoryContext) a->p[0], (const Node *) a->p[1], (Index) a->w[1], (ParamListInfo) a->p[2], (SiftAggInput *) a->p[3], (SiftAggRangeSet *) a->p[4]));
		else if (a->w[0] == 5)
		{
			const Node *n = (const Node *) a->p[0];
			*a = (CoreAArgs) {.p = {NULL, n && IsA(n, RestrictInfo) ? (void *) ((const RestrictInfo *) n)->clause : (void *) n, n && a->b[0] ? nodeToString(n) : NULL}, .u = {n && IsA(n, Const) ? (uint64) ((const Const *) n)->constvalue : 0}, .b = {false, n && (IsA(n, CaseWhen) || IsA(n, ArrayExpr)), n && IsA(n, CaseWhen)}};
		}
		else
			*a = (CoreAArgs) {.b = {a->s[0] == 0 ? sift_agg_session_dependent((Node *) a->p[0]) : false, a->s[0] == 1 ? sift_agg_fuse_virtual_expr_may_raise(NULL, (const Node *) a->p[0]) : false, a->s[0] == 2 ? sift_agg_fuse_expr_may_raise(NULL, (const Node *) a->p[0]) : false, false, false, a->s[0] == 3 ? (!agg_node_quiet((Node *) a->p[0]) || agg_node_has_extern_param((const Node *) a->p[0])) : a->s[0] == 4 ? !agg_node_quiet((Node *) a->p[0]) : false}};
	}
	else if (op == 23)
	{
		PlanState  *ps = (PlanState *) a->p[0];
		const Plan *p = a->w[0] <= 1 ? ps->plan : NULL;
		List	   *fl = NIL, *pr = NIL;
		if (a->w[0] == 0)
		{
			bool		qok = a->b[3] && !ps->initPlan && !ps->subPlan && sift_agg_plan_scan_quals(ps, &fl, &pr);
			*a = (CoreAArgs) {.p = {NULL, ps->state ? ps->state->es_snapshot : NULL, outerPlanState(ps), innerPlanState(ps), (void *) p, ps->state ? ps->state->es_plannedstmt : NULL, qok ? list_concat_copy(fl, pr) : NIL, qok ? (void *) ((ScanState *) ps)->ss_currentRelation : NULL}, .s = {(int32) nodeTag(p)}, .f = {p->plan_rows}, .b = {sift_enable_dim_cache, ps->initPlan || ps->subPlan, IsA(p, Gather) && !p->qual, false, qok}};
		}
		else if (a->w[0] == 1)
		{
			void	   *bis_q = NULL;
			if (IsA(p, BitmapIndexScan))
			{
				Relation	ix = index_open(((const BitmapIndexScan *) p)->indexid, AccessShareLock);
				bis_q = list_concat_copy(((const BitmapIndexScan *) p)->indexqualorig, RelationGetIndexPredicate(ix));
				index_close(ix, AccessShareLock);
			}
			*a = (CoreAArgs) {
				.p = {NULL, IsA(ps, SubqueryScanState) ? (void *) ((SubqueryScanState *) ps)->subplan : IsA(ps, CteScanState) ? (void *) ((CteScanState *) ps)->cteplanstate : IsA(ps, AppendState) ? (void *) ((AppendState *) ps)->appendplans : IsA(ps, MergeAppendState) ? (void *) ((MergeAppendState *) ps)->mergeplans : IsA(ps, BitmapAndState) ? (void *) ((BitmapAndState *) ps)->bitmapplans : IsA(ps, BitmapOrState) ? (void *) ((BitmapOrState *) ps)->bitmapplans : IsA(ps, IndexScanState) ? (void *) ((IndexScanState *) ps)->iss_RelationDesc : IsA(ps, IndexOnlyScanState) ? (void *) ((IndexOnlyScanState *) ps)->ioss_RelationDesc : NULL, (IsA(ps, ScanState) || IsA(ps, SeqScanState) || IsA(ps, IndexScanState) || IsA(ps, IndexOnlyScanState) || IsA(ps, BitmapHeapScanState)) ? (void *) ((ScanState *) ps)->ss_currentRelation : NULL, IsA(p, CustomScan) && ((const CustomScan *) p)->methods == &sift_agg_two_plan_methods ? sift_agg_two_input_states((const CustomScanState *) ps) : NIL, bis_q, a->p[6] ? sift_dimcache_keyed_identity(ps, (const List *) a->p[6]) : NULL},
				.w = {0, IsA(ps, SubqueryScanState) ? 3U : IsA(p, BitmapHeapScan) ? 4U : IsA(ps, AppendState) ? 5U : IsA(ps, MergeAppendState) ? 6U : (IsA(p, HashJoin) || IsA(p, MergeJoin)) ? 7U : IsA(ps, NestLoopState) ? 8U : IsA(ps, LimitState) ? 9U : (IsA(ps, IndexScanState) || IsA(ps, IndexOnlyScanState)) ? 10U : IsA(ps, CteScanState) ? 11U : (IsA(p, Gather) || IsA(p, GatherMerge) || IsA(p, Agg) || IsA(p, Unique) || IsA(p, Sort) || IsA(p, IncrementalSort) || IsA(p, Material) || IsA(p, Memoize) || IsA(p, Result) || IsA(p, Hash)) ? 2U : 0U, IsA(p, BitmapAnd) ? 2U : IsA(p, BitmapOr) ? 3U : 0U},
				.s = {IsA(ps, AppendState) ? ((AppendState *) ps)->as_nplans : IsA(ps, MergeAppendState) ? ((MergeAppendState *) ps)->ms_nplans : IsA(ps, BitmapAndState) ? ((BitmapAndState *) ps)->nplans : IsA(ps, BitmapOrState) ? ((BitmapOrState *) ps)->nplans : 0},
				.b = {!p->qual && !p->initPlan && !ps->subPlan && !p->parallel_aware && !ps->chgParam, IsA(ps, SubqueryScanState) && expression_returns_set((Node *) p->targetlist), ps->state && (ps->state->es_epq_active || !ScanDirectionIsForward(ps->state->es_direction)), p->parallel_aware}};
		}
		else if (a->w[0] == 2)
		{
			Relation	h = (Relation) a->p[0], bt = (Relation) a->p[1];
			TupleDesc	d = RelationGetDescr(h);
			*(RelFileLocator *) a->p[4] = h->rd_locator;
			*(RelFileLocator *) a->p[5] = bt->rd_locator;
			*a = (CoreAArgs) {.p = {NULL, NULL, RelationGetIndexPredicate(bt), d}, .w = {0, d->tdtypeid, (uint32) (d->constr ? d->constr->num_defval : 0)}, .s = {d->natts, d->tdtypmod}, .b = {h->rd_rel->relkind == RELKIND_RELATION && h->rd_rel->relam == HEAP_TABLE_AM_OID && bt->rd_rel->relam == BTREE_AM_OID && bt->rd_index->indisvalid}};
		}
		else
		{
			Form_pg_attribute fa = TupleDescAttr((TupleDesc) a->p[0], a->s[0]);
			*a = (CoreAArgs) {.w = {0, fa->atttypid, fa->attcollation, (uint8) fa->attgenerated, (uint8) fa->attidentity}, .s = {0, fa->atttypmod}, .b = {fa->attnotnull, fa->attisdropped, fa->atthasdef, fa->atthasmissing}};
		}
	}
	else if (op == 24)
	{
		const Plan *p = (const Plan *) a->p[0];
		check_stack_depth();
		if (a->w[0] == 0)
			*a = (CoreAArgs) {.p = {NULL, p->extParam, p->lefttree, p->righttree, p->targetlist, p->qual, p->initPlan, (IsA(p, Append) || IsA(p, MergeAppend)) ? (void *) sift_pg_append_part_prune((const PlannedStmt *) a->p[1], p) : p->allParam}, .s = {(int32) nodeTag(p)}, .b = {!bms_is_empty(p->extParam), agg_node_quiet((Node *) p->targetlist), IsA(p, Append) ? SIFT_APPEND_HAS_PART_PRUNE((const Append *) p) : IsA(p, MergeAppend) && SIFT_MERGEAPPEND_HAS_PART_PRUNE((const MergeAppend *) p), IsA(p, Sort) || IsA(p, IncrementalSort) || IsA(p, Gather) || IsA(p, GatherMerge)}};
		else if (a->w[0] == 1)
			*a = (CoreAArgs) {
				.p = {NULL, NULL, IsA(p, Result) ? (void *) ((const Result *) p)->resconstantqual : (IsA(p, HashJoin) || IsA(p, MergeJoin) || IsA(p, NestLoop)) ? (void *) ((const Join *) p)->joinqual : IsA(p, IndexScan) ? (void *) ((const IndexScan *) p)->indexqual : IsA(p, IndexOnlyScan) ? (void *) ((const IndexOnlyScan *) p)->indexqual : IsA(p, BitmapIndexScan) ? (void *) ((const BitmapIndexScan *) p)->indexqual : IsA(p, BitmapHeapScan) ? (void *) ((const BitmapHeapScan *) p)->bitmapqualorig : IsA(p, TidScan) ? (void *) ((const TidScan *) p)->tidquals : IsA(p, TidRangeScan) ? (void *) ((const TidRangeScan *) p)->tidrangequals : IsA(p, FunctionScan) ? (void *) ((const FunctionScan *) p)->functions : IsA(p, ValuesScan) ? (void *) ((const ValuesScan *) p)->values_lists : IsA(p, Hash) ? (void *) ((const Hash *) p)->hashkeys : IsA(p, TableFuncScan) ? (void *) ((const TableFuncScan *) p)->tablefunc : IsA(p, SampleScan) ? (void *) ((const SampleScan *) p)->tablesample : IsA(p, Limit) ? (void *) ((const Limit *) p)->limitCount : IsA(p, WindowAgg) ? (void *) ((const WindowAgg *) p)->startOffset : IsA(p, Memoize) ? (void *) ((const Memoize *) p)->param_exprs : IsA(p, CustomScan) ? (void *) ((const CustomScan *) p)->custom_exprs : NULL, IsA(p, HashJoin) ? (void *) ((const HashJoin *) p)->hashclauses : IsA(p, MergeJoin) ? (void *) ((const MergeJoin *) p)->mergeclauses : IsA(p, NestLoop) ? (void *) ((const NestLoop *) p)->nestParams : IsA(p, IndexScan) ? (void *) ((const IndexScan *) p)->indexqualorig : IsA(p, IndexOnlyScan) ? (void *) ((const IndexOnlyScan *) p)->recheckqual : IsA(p, BitmapIndexScan) ? (void *) ((const BitmapIndexScan *) p)->indexqualorig : IsA(p, Limit) ? (void *) ((const Limit *) p)->limitOffset : IsA(p, WindowAgg) ? (void *) ((const WindowAgg *) p)->endOffset : IsA(p, Memoize) ? (void *) ((const Memoize *) p)->hashOperators : IsA(p, CustomScan) ? (void *) ((const CustomScan *) p)->custom_private : NULL, IsA(p, HashJoin) ? (void *) ((const HashJoin *) p)->hashkeys : IsA(p, IndexScan) ? (void *) ((const IndexScan *) p)->indexorderby : IsA(p, IndexOnlyScan) ? (void *) ((const IndexOnlyScan *) p)->indexorderby : IsA(p, WindowAgg) ? (void *) ((const WindowAgg *) p)->runCondition : IsA(p, CustomScan) ? (void *) ((const CustomScan *) p)->custom_scan_tlist : NULL, IsA(p, IndexScan) ? (void *) ((const IndexScan *) p)->indexorderbyorig : IsA(p, IndexOnlyScan) ? (void *) ((const IndexOnlyScan *) p)->indextlist : NULL, IsA(p, IndexScan) ? (void *) ((const IndexScan *) p)->indexorderbyops : IsA(p, BitmapAnd) ? (void *) ((const BitmapAnd *) p)->bitmapplans : IsA(p, BitmapOr) ? (void *) ((const BitmapOr *) p)->bitmapplans : IsA(p, Agg) ? (void *) ((const Agg *) p)->chain : IsA(p, SubqueryScan) ? (void *) ((const SubqueryScan *) p)->subplan : IsA(p, Append) ? (void *) ((const Append *) p)->appendplans : IsA(p, MergeAppend) ? (void *) ((const MergeAppend *) p)->mergeplans : IsA(p, CustomScan) ? (void *) ((const CustomScan *) p)->custom_plans : NULL},
				.w = {0, IsA(p, IndexScan) ? ((const IndexScan *) p)->indexid : IsA(p, IndexOnlyScan) ? ((const IndexOnlyScan *) p)->indexid : IsA(p, BitmapIndexScan) ? ((const BitmapIndexScan *) p)->indexid : InvalidOid, (IsA(p, IndexScan) || IsA(p, IndexOnlyScan) || IsA(p, BitmapIndexScan) || IsA(p, BitmapHeapScan) || IsA(p, TidScan) || IsA(p, TidRangeScan) || IsA(p, SeqScan) || IsA(p, CustomScan)) ? ((const Scan *) p)->scanrelid : 0, IsA(p, Result) ? 1U : IsA(p, HashJoin) ? 2U : IsA(p, MergeJoin) ? 3U : IsA(p, NestLoop) ? 4U : (IsA(p, IndexScan) || IsA(p, IndexOnlyScan) || IsA(p, BitmapIndexScan) || IsA(p, BitmapHeapScan) || IsA(p, TidScan) || IsA(p, TidRangeScan) || IsA(p, SeqScan) || IsA(p, FunctionScan) || IsA(p, ValuesScan)) ? 5U : (IsA(p, BitmapAnd) || IsA(p, BitmapOr)) ? 6U : IsA(p, Limit) ? 7U : (IsA(p, WindowAgg) || IsA(p, Sort) || IsA(p, IncrementalSort) || IsA(p, Unique) || IsA(p, GatherMerge) || IsA(p, Hash) || IsA(p, Memoize)) ? 8U : IsA(p, Agg) ? 9U : (IsA(p, Group) || IsA(p, SetOp) || IsA(p, RecursiveUnion)) ? 10U : IsA(p, SubqueryScan) ? 11U : IsA(p, CteScan) ? 12U : IsA(p, Append) ? 13U : IsA(p, MergeAppend) ? 14U : IsA(p, CustomScan) ? 15U : IsA(p, Material) ? 16U : (IsA(p, Gather) || IsA(p, NamedTuplestoreScan) || IsA(p, WorkTableScan)) ? 17U : (IsA(p, TableFuncScan) || IsA(p, SampleScan)) ? 18U : 0U, IsA(p, Hash) ? 1U : IsA(p, WindowAgg) ? 2U : IsA(p, Sort) ? 3U : IsA(p, Memoize) ? 4U : 0U},
				.s = {0, (IsA(p, HashJoin) || IsA(p, MergeJoin) || IsA(p, NestLoop)) ? (int32) ((const Join *) p)->jointype : IsA(p, Limit) ? (int32) ((const Limit *) p)->limitOption : IsA(p, Memoize) ? ((const Memoize *) p)->numKeys : IsA(p, CteScan) ? ((const CteScan *) p)->ctePlanId : 0},
				.b = {IsA(p, Limit) ? ((((const Limit *) p)->limitCount && !agg_int_const_in(((const Limit *) p)->limitCount, 0, PG_INT64_MAX, true)) || (((const Limit *) p)->limitOffset && !agg_int_const_in(((const Limit *) p)->limitOffset, 0, PG_INT64_MAX, true))) : IsA(p, WindowAgg) ? (agg_window_frame_raises(((const WindowAgg *) p)->frameOptions, ((const WindowAgg *) p)->startOffset, ((const WindowAgg *) p)->endOffset) || OidIsValid(((const WindowAgg *) p)->startInRangeFunc) || OidIsValid(((const WindowAgg *) p)->endInRangeFunc)) : IsA(p, CustomScan) && sift_has_agg_spec((const CustomScan *) p), IsA(p, WindowAgg) ? (!agg_node_quiet((Node *) ((const WindowAgg *) p)->runCondition) || agg_node_has_param((Node *) ((const WindowAgg *) p)->runCondition)) : IsA(p, CustomScan) && sift_agg_packed_has_volatile((Node *) ((const CustomScan *) p)->custom_private), IsA(p, CustomScan) && ((const CustomScan *) p)->methods == &sift_agg_plan_methods, IsA(p, CustomScan) && ((const CustomScan *) p)->methods && ((const CustomScan *) p)->methods->CustomName && strcmp(((const CustomScan *) p)->methods->CustomName, "Sift Two-Level Aggregate") == 0, IsA(p, CustomScan) && ((const CustomScan *) p)->methods == &sift_agg_first_plan_methods}};
		else if (a->w[0] == 2)
			*a = (CoreAArgs) {
				.p = {NULL, IsA(p, Sort) ? ((const Sort *) p)->sortColIdx : IsA(p, IncrementalSort) ? ((const IncrementalSort *) p)->sort.sortColIdx : IsA(p, GatherMerge) ? ((const GatherMerge *) p)->sortColIdx : IsA(p, Unique) ? ((const Unique *) p)->uniqColIdx : IsA(p, Agg) ? ((const Agg *) p)->grpColIdx : IsA(p, Group) ? ((const Group *) p)->grpColIdx : IsA(p, SetOp) ? SIFT_SETOP_COL_IDX((const SetOp *) p) : IsA(p, RecursiveUnion) ? ((const RecursiveUnion *) p)->dupColIdx : IsA(p, Limit) ? ((const Limit *) p)->uniqColIdx : IsA(p, MergeAppend) ? ((const MergeAppend *) p)->sortColIdx : IsA(p, WindowAgg) ? (a->b[0] ? ((const WindowAgg *) p)->ordColIdx : ((const WindowAgg *) p)->partColIdx) : NULL, IsA(p, Sort) ? ((const Sort *) p)->sortOperators : IsA(p, IncrementalSort) ? ((const IncrementalSort *) p)->sort.sortOperators : IsA(p, GatherMerge) ? ((const GatherMerge *) p)->sortOperators : IsA(p, Unique) ? ((const Unique *) p)->uniqOperators : IsA(p, Agg) ? ((const Agg *) p)->grpOperators : IsA(p, Group) ? ((const Group *) p)->grpOperators : IsA(p, SetOp) ? SIFT_SETOP_OPERATORS((const SetOp *) p) : IsA(p, RecursiveUnion) ? ((const RecursiveUnion *) p)->dupOperators : IsA(p, Limit) ? ((const Limit *) p)->uniqOperators : IsA(p, MergeAppend) ? ((const MergeAppend *) p)->sortOperators : IsA(p, WindowAgg) ? (a->b[0] ? ((const WindowAgg *) p)->ordOperators : ((const WindowAgg *) p)->partOperators) : NULL, IsA(p, Unique) ? ((const Unique *) p)->uniqCollations : NULL},
				.s = {IsA(p, Sort) ? ((const Sort *) p)->numCols : IsA(p, IncrementalSort) ? ((const IncrementalSort *) p)->sort.numCols : IsA(p, GatherMerge) ? ((const GatherMerge *) p)->numCols : IsA(p, Unique) ? ((const Unique *) p)->numCols : IsA(p, Agg) ? ((const Agg *) p)->numCols : IsA(p, Group) ? ((const Group *) p)->numCols : IsA(p, SetOp) ? ((const SetOp *) p)->numCols : IsA(p, RecursiveUnion) ? ((const RecursiveUnion *) p)->numCols : IsA(p, Limit) ? ((const Limit *) p)->uniqNumCols : IsA(p, MergeAppend) ? ((const MergeAppend *) p)->numCols : IsA(p, WindowAgg) ? (a->b[0] ? ((const WindowAgg *) p)->ordNumCols : ((const WindowAgg *) p)->partNumCols) : 0}};
		else if (a->w[0] == 3)
		{
			const TargetEntry *tle = get_tle_by_resno(p->targetlist, (AttrNumber) a->s[1]);
			*a = (CoreAArgs) {.w = {0, tle ? exprType((const Node *) tle->expr) : InvalidOid}, .b = {tle != NULL}};
		}
		else if (a->w[0] == 4)
		{
			const PlannedStmt *pl = (const PlannedStmt *) a->p[0];
			const RangeTblEntry *rte = a->w[1] > 0 ? rt_fetch(a->w[1], pl->rtable) : NULL;
			const SubPlan *sp = a->w[1] == 0 ? (const SubPlan *) a->p[1] : NULL;
			*a = (CoreAArgs) {.p = {NULL, NULL, pl ? pl->subplans : NIL, pl ? pl->appendRelations : NIL, sp ? sp->args : NIL, sp ? sp->testexpr : NULL, pl ? pl->planTree : NULL}, .s = {sp ? sp->plan_id : 0}, .b = {rte ? (agg_rte_raises_itself(rte) || rte->relkind == RELKIND_FOREIGN_TABLE || (rte->inh && has_subclass(rte->relid))) : sp && (sp->subLinkType == CTE_SUBLINK || sp->subLinkType == EXISTS_SUBLINK || sp->subLinkType == ANY_SUBLINK || sp->subLinkType == ALL_SUBLINK), sp && sp->useHashTable}};
		}
		else if (a->b[0])
			*a = (CoreAArgs) {.w = {0, ((const AppendRelInfo *) a->p[0])->child_relid, ((const AppendRelInfo *) a->p[0])->parent_reloid}};
		else if (a->b[1])
		{
			if (a->p[2])
			{
				foreach_ptr(SiftAggFuseArm, ar, sift_agg_fuse_reg((EState *) a->p[0])->arms)
					if (ar->owner && ((const PlanState *) ar->owner)->plan == a->p[2])
						a->b[2] = true, a->w[2] = ar->raise_mask;
			}
			else
				*a = (CoreAArgs) {.p = {NULL, NULL, a->p[3] ? (void *) ((const NestLoopParam *) a->p[3])->paramval : NULL}, .s = {a->p[3] ? ((const NestLoopParam *) a->p[3])->paramno : 0}};
		}
		else
		{
			SiftAggSpec *sp = sift_agg_spec_unpack((List *) a->p[0], NULL);
			bool		skip = false, bad = a->b[2] ? sift_agg_fuse_probe_spec_may_raise(sp, (const SiftAggScanSrc *) a->p[1]) : sift_agg_fuse_spec_may_raise(sp, (uint8) a->w[1], &skip);
			sift_agg_spec_free(sp);
			*a = (CoreAArgs) {.b = {bad, skip}};
		}
	}
	else if (op == 25)
	{
		if (a->w[0] == 0)
		{
			PlannerInfo *r = (PlannerInfo *) a->p[0];
			RelOptInfo *dim = (RelOptInfo *) a->p[1], *sl = dim->relid ? r->simple_rel_array[dim->relid] : NULL;
			Index		orig = dim->relid, rti = orig;
			RangeTblEntry *rte;
			if (!orig || dim->rtekind != RTE_SUBQUERY || (sl && sl->subroot == dim->subroot))
				return;
			rte = planner_rt_fetch(rti, r);
			if (sl)
			{
				SubqueryScan *sc = castNode(SubqueryScan, (Plan *) a->p[2]);
				RelOptInfo *reg = makeNode(RelOptInfo);
				rte = copyObject(rte), rte->subquery = NULL, expand_planner_arrays(r, 1), r->parse->rtable = lappend(r->parse->rtable, rte), r->simple_rte_array[rti = list_length(r->parse->rtable)] = rte, sc->scan.scanrelid = rti;
				ChangeVarNodes((Node *) (sc->scan.plan.targetlist = copyObject(sc->scan.plan.targetlist)), orig, rti, 0), ChangeVarNodes((Node *) (sc->scan.plan.qual = copyObject(sc->scan.plan.qual)), orig, rti, 0);
				*reg = *dim, reg->relid = rti, reg->relids = bms_make_singleton(rti), dim = reg;
			}
			r->simple_rel_array[rti] = dim;
			foreach_node(TargetEntry, te, dim->subroot->processed_tlist)
				if (!te->resjunk && te->resno > list_length(rte->eref->colnames))
					rte->eref->colnames = lappend(rte->eref->colnames, makeString(te->resname));
		}
		else if (a->w[0] == 1)
		{
			Aggref	   *ag = makeNode(Aggref);
			*ag = (Aggref) {.xpr = {T_Aggref}, .aggfnoid = a->w[1], .aggtype = a->w[2], .aggcollid = a->w[3], .inputcollid = a->w[4], .aggstar = a->b[0], .aggfilter = (Expr *) a->p[0], .args = (List *) a->p[1], .aggargtypes = (List *) a->p[2], .aggorder = (List *) a->p[3], .aggkind = AGGKIND_NORMAL, .aggsplit = AGGSPLIT_SIMPLE, .aggno = -1, .aggtransno = -1, .location = a->s[0]};
			a->p[4] = ag;
		}
		else if (a->w[0] == 3)
			a->p[1] = a->s[1] == 1 ? (void *) list_make2(a->p[0], a->p[2]) : a->s[1] == 2 ? (void *) list_copy_tail((const List *) a->p[0], a->s[0]) : a->s[1] == 3 ? (void *) list_copy((const List *) a->p[0]) : a->s[1] == 4 ? (void *) list_concat((List *) a->p[0], (List *) a->p[2]) : a->s[1] == 5 ? (list_free((List *) a->p[0]), NULL) : a->s[1] == 6 ? (bms_free((Bitmapset *) a->p[0]), NULL) : a->b[0] ? (void *) bms_add_member((Bitmapset *) a->p[0], a->s[0]) : a->b[1] ? (void *) lappend_oid((List *) a->p[0], a->w[1]) : a->b[2] ? (void *) lappend_int((List *) a->p[0], a->s[0]) : (void *) lappend((List *) a->p[0], a->p[2]);
		else if (a->w[0] == 4)
			a->b[4] ? (void) (((CustomScanState *) a->p[0])->custom_ps = (List *) a->p[1]) : a->b[0] ? (void) (((CustomScan *) a->p[0])->custom_scan_tlist = (List *) a->p[1]) : a->b[1] ? (void) (a->b[2] = IsA((Plan *) a->p[0], CustomScan) && ((CustomScan *) a->p[0])->methods == &sift_agg_window_plan_methods) : a->b[3] ? (void) (a->p[2] = flatCopyTargetEntry((TargetEntry *) a->p[0]), a->p[1] ? (void) (((TargetEntry *) a->p[2])->expr = (Expr *) a->p[1]) : (void) 0) : (void) (*a = (CoreAArgs) {.p = {NULL, sift_vn_rewrite_aggs((Node *) ((CustomScan *) ((CustomScanState *) a->p[0])->ss.ps.plan)->custom_scan_tlist), ((CustomScan *) ((CustomScanState *) a->p[0])->ss.ps.plan)->custom_scan_tlist, ((CustomScanState *) a->p[0])->custom_ps}});
		else if (a->w[0] == 5)
			ChangeVarNodes((Node *) (a->p[1] = copyObject((Expr *) a->p[0])), a->s[0], 1, 0);
		else if (a->w[0] == 6)
			a->s[1] = a->b[0] ? (int32) bms_is_subset((const Bitmapset *) a->p[0], (const Bitmapset *) a->p[1]) : bms_next_member((const Bitmapset *) a->p[0], a->s[0]);
		else
			a->b[1] ? (void) (*a = (CoreAArgs) {.p = {NULL, ((const WindowFunc *) a->p[0])->aggfilter}, .w = {0, ((const WindowFunc *) a->p[0])->winfnoid, ((const WindowFunc *) a->p[0])->wintype, ((const WindowFunc *) a->p[0])->wincollid, ((const WindowFunc *) a->p[0])->inputcollid}, .s = {((const WindowFunc *) a->p[0])->location}, .b = {((const WindowFunc *) a->p[0])->winstar}}) : (void) (a->u[0] = a->b[0] ? (uint64) list_nth_oid((const List *) a->p[0], a->s[0]) : (uint64) list_nth_int((const List *) a->p[0], a->s[0]));
	}
}

static void
ca_op_c1(uint32 op, CoreAArgs *a)
{
	if (op == 30)
	{
		if (a->w[0] == 0)
		{
			bool		fx;
			const TupleTableSlotOps *ops = ExecGetResultSlotOps((PlanState *) a->p[1], &fx);
			*a = (CoreAArgs) {.p = {NULL, NULL, CreateTemplateTupleDesc(a->s[0]), MakeSingleTupleTableSlot(CreateTupleDescCopy(ExecGetResultType((PlanState *) a->p[1])), ops ? ops : &TTSOpsVirtual)}};
		}
		else if (a->w[0] == 1)
			a->b[0] ? (sift_tupdesc_finalize((TupleDesc) a->p[0]), (void) (a->p[1] = MakeSingleTupleTableSlot((TupleDesc) a->p[0], &TTSOpsVirtual))) : TupleDescInitEntry((TupleDesc) a->p[0], a->s[0], NULL, a->w[1], a->s[1], 0);
		else if (a->w[0] == 2)
		{
			HASHCTL		ctl = {.keysize = sizeof(MinimalTuple), .entrysize = sizeof(KeyedProbe), .hash = ca_dk_hash, .match = ca_dk_cmp, .hcxt = (MemoryContext) a->p[0]};
			a->p[1] = hash_create("sift keyed dimension probes", 32, &ctl, HASH_ELEM | HASH_FUNCTION | HASH_COMPARE | HASH_CONTEXT);
		}
		else if (a->w[0] == 3)
		{
			MinimalTuple key = (MinimalTuple) a->p[1];
			KeyedProbe *p = hash_search((HTAB *) a->p[0], &key, a->b[1] ? HASH_ENTER : HASH_FIND, NULL);
			a->b[0] = p != NULL;
			a->b[1] ? (void) (*p = (KeyedProbe) {memcpy(MemoryContextAlloc((MemoryContext) a->p[3], a->w[1]), a->p[1], a->w[1]), a->p[2] ? memcpy(MemoryContextAlloc((MemoryContext) a->p[3], a->w[2]), a->p[2], a->w[2]) : NULL}) : (p && p->row) ? (ExecForceStoreMinimalTuple(p->row, (TupleTableSlot *) a->p[2], false), (void) (a->p[3] = a->p[2])) : (void) 0;
		}
		else if (a->w[0] == 4)
		{
			TupleTableSlot *ks = (TupleTableSlot *) a->p[1];
			if (a->b[0] || a->b[1] || a->b[3])
				a->b[0] ? (void) (ks->tts_values[a->s[0]] = slot_getattr((TupleTableSlot *) a->p[0], a->s[1], &ks->tts_isnull[a->s[0]])) : a->b[1] ? (void) (((PlanState *) a->p[0])->state->es_param_exec_vals[a->s[1]] = (ParamExecData) {.value = ks->tts_values[a->s[0]], .isnull = ks->tts_isnull[a->s[0]]}, ((PlanState *) a->p[0])->chgParam = bms_add_member(((PlanState *) a->p[0])->chgParam, a->s[1])) : ExecForceStoreMinimalTuple(memcpy(MemoryContextAlloc((MemoryContext) a->p[0], a->w[1]), a->p[1], a->w[1]), (TupleTableSlot *) a->p[2], false);
			else
			{
				MemoryContext old = MemoryContextSwitchTo((MemoryContext) a->p[2]);
				MinimalTuple t;
				a->b[2] ? slot_getallattrs(ks) : (void) 0;
				t = ca_flat_tup(ks);
				MemoryContextSwitchTo(old);
				*a = (CoreAArgs) {.p = {NULL, NULL, NULL, t}, .w = {0, t->t_len}};
			}
		}
		else if (a->w[0] == 5)
		{
			PlanState  *ps = (PlanState *) a->p[0];
			a->s[0] == 0 ? (ExecReScan(ps), (void) (a->p[1] = ExecProcNode(ps))) : a->s[0] == 1 ? (void) (*a = (CoreAArgs) {.p = {NULL, ps->ps_ExprContext->ecxt_outertuple = ExecProcNode(outerPlanState(ps)), ((NestLoopState *) ps)->nl_NullInnerTupleSlot}}) : a->s[0] == 2 ? (void) (*(a->b[0] ? &ps->ps_ExprContext->ecxt_innertuple : &ps->ps_ExprContext->ecxt_scantuple) = (TupleTableSlot *) a->p[1], a->p[2] = ps->ps_ProjInfo ? ExecProject(ps->ps_ProjInfo) : a->p[1]) : (void) (*a = (CoreAArgs) {.p = {NULL, ps->instrument, ps->ps_ExprContext}, .b = {a->p[3] && !TupIsNull((TupleTableSlot *) a->p[3])}});
		}
		else
			a->s[0] == 0 ? (void) ExecClearTuple((TupleTableSlot *) a->p[0]) : a->s[0] == 1 ? (void) (a->p[1] = ExecStoreVirtualTuple((TupleTableSlot *) a->p[0])) : a->s[0] == 2 ? ResetExprContext((ExprContext *) a->p[0]) : a->s[0] == 3 ? InstrStartNode((SiftNodeInstr *) a->p[0]) : a->s[0] == 4 ? InstrStopNode((SiftNodeInstr *) a->p[0], a->f[0]) : ExecDropSingleTupleTableSlot((TupleTableSlot *) a->p[0]);
	}
	else if (op == 31)
	{
		if (a->w[0] == 0)
		{
			MemoryContext old = MemoryContextSwitchTo((MemoryContext) a->p[1]);
			*(SiftAggFifo *) a->p[0] = (SiftAggFifo) {AllocSetContextCreate((MemoryContext) a->p[1], "sift agg tuple", ALLOCSET_SMALL_SIZES), tuplestore_begin_heap(false, false, Max(work_mem, SIFT_AGG_FIFO_MIN_KB))};
			MemoryContextSwitchTo(old);
		}
		else if (a->w[0] == 1)
			a->s[0] == 0 ? (void) (tuplestore_putvalues((Tuplestorestate *) a->p[0], (TupleDesc) a->p[1], (Datum *) a->p[2], (bool *) a->p[3]), a->b[0] = true) : a->s[0] == 1 ? (void) (a->b[0] = tuplestore_gettupleslot((Tuplestorestate *) a->p[0], true, false, (TupleTableSlot *) a->p[1])) : a->s[0] == 2 ? tuplestore_clear((Tuplestorestate *) a->p[0]) : a->s[0] == 3 ? tuplestore_end((Tuplestorestate *) a->p[0]) : (void) (a->p[1] = GetMemoryChunkContext(a->p[0]));
		else if (a->w[0] == 2)
		{
			SiftAggSpec *spec = (SiftAggSpec *) a->p[0];
			PlanState  *ps = (PlanState *) a->p[1];
			MemoryContext cx = a->p[2] ? (MemoryContext) a->p[2] : ps->state->es_query_cxt, old = MemoryContextSwitchTo(cx);
			List	   *unc = sift_agg_bq_uncast(spec->vqual);
			*a = (CoreAArgs) {.p = {NULL, NULL, NULL, sift_agg_pgqual_prepare(cx, ps, spec->vqual, spec->vqual_ordered), sift_agg_pgqual_prepare(cx, ps, unc, spec->vqual_ordered), a->b[0] && spec->ext ? ExecInitQual(spec->ext->heap_where, ps) : NULL, cx}};
			list_free(unc);
			MemoryContextSwitchTo(old);
		}
		else if (a->w[0] == 3)
		{
			SiftAggPgItem it;
			SiftAggPgIn pin[SIFT_AGG_MAX_COLS];
			sift_agg_pgexpr_item_at((const SiftAggSpec *) a->p[0], a->s[0], &it);
			for (int c = 0; c < it.nin; c++)
				pin[c] = (SiftAggPgIn) {.typid = it.col[c].typid, .scale = it.col[c].scale};
			((SiftAggPgExpr *) (a->p[3] = sift_agg_pgexpr_open((MemoryContext) a->p[1], (PlanState *) a->p[2], it.expr, it.nin, pin)))->restype = it.restype;
		}
		else if (a->w[0] == 4)
			a->s[0] == 0 ? (void) (a->p[4] = a->b[0] ? (void *) CreateExprContext(((const SiftAggSpec *) a->p[0])->exec->ps->state) : (void *) sift_agg_key_expr_new((MemoryContext) a->p[0], (PlanState *) a->p[1], (const SiftAggExt *) a->p[2], (Expr *) a->p[3])) : a->s[0] == 1 ? (void) (a->b[0] = sift_agg_pgexpr_exec((Node *) a->p[0])) : a->s[0] == 2 ? sift_agg_pgexpr_reset_cache((SiftAggPgExpr *) a->p[0]) : a->s[0] == 3 ? sift_agg_key_expr_reset((SiftAggKeyExpr *) a->p[0]) : (void) (a->b[0] = ((const Aggref *) a->p[0])->aggkind == AGGKIND_ORDERED_SET && ((const Aggref *) a->p[0])->aggdistinct == NIL && sift_agg_osa_eligible((const Aggref *) a->p[0]));
		else if (a->w[0] == 8)
		{
			AggGenAgg  *ga = a->b[1] ? NULL : a->s[0] == 0 ? ((AggGen *) a->p[0])->agg[a->s[1]] : (AggGenAgg *) a->p[0];
			a->b[1] ? (void) (*a = (CoreAArgs) {.p = {NULL, ((AggGen *) a->p[0])->cx, ((AggGen *) a->p[0])->tmp, ((AggGen *) a->p[0])->tmp ? ((AggGen *) a->p[0])->tmp->ecxt_per_tuple_memory : NULL}}) : a->s[0] == 0 ? (void) (*a = (CoreAArgs) {.p = {NULL, ga}, .s = {0, ga->hll_vec ? ga->col[ga->arg[0].col].vec : 0}, .b = {ga->hll_vec}}) : a->s[0] == 1 ? (void) (*a = (CoreAArgs) {.p = {NULL, ga->mode, ga->held}, .w = {0, ga->ref->aggfnoid, ga->nargs > 0 ? ga->arg[0].typid : 0, ga->ref->inputcollid, ga->ref->aggorder ? ((SortGroupClause *) linitial(ga->ref->aggorder))->sortop : 0, ga->nsid}, .s = {0, ga->nargs}, .b = {ga->nargs > 0 && ga->arg[0].varies}}) : a->s[0] == 2 ? (void) (ga->mode = (struct AggMode *) a->p[1]) : a->s[0] == 3 ? (void) (ga->held = (struct AggOsaHeld *) a->p[1]) : (void) (ga->nsid = a->w[5]);
		}
		else
			a->w[0] == 5 ? agg_gen_sort_put_weighted(((AggGenAgg *) a->p[0])->sort, a->w[1], (const Datum *) &a->u[0], (const bool *) &a->b[0], a->i[0]) : a->w[0] == 6 ? agg_gen_keep_result((AggGen *) a->p[0], (AggGenAgg *) a->p[1], (AggAcc *) a->p[2], (Datum) a->u[0], false) : agg_gen_sort_each(((AggGenAgg *) a->p[0])->sort, sift_ca_osa_hold_pair, a->p[1]);
	}
	else if (op == 32)
	{
		if (a->w[0] == 0)
		{
			PlannerInfo *r = (PlannerInfo *) a->p[0];
			RelOptInfo *in = (RelOptInfo *) a->p[4];
			*a = (CoreAArgs) {.p = {NULL, r->parse, in->cheapest_total_path, in->consider_parallel && in->partial_pathlist ? linitial(in->partial_pathlist) : NULL, NULL, sift_agg_rows_store_path(r, in), r->parse->limitCount, r->parse->limitOffset}, .s = {r->simple_rel_array_size}};
		}
		else if (a->w[0] == 1)
		{
			PlannerInfo *r = (PlannerInfo *) a->p[0];
			const RelOptInfo *rel = r->simple_rel_array[a->s[0]];
			AggPlan		p = {0};
			bool		ok = rel && (rel->reloptkind == RELOPT_BASEREL || rel->reloptkind == RELOPT_OTHER_MEMBER_REL) && planner_rt_fetch(a->s[0], r)->rtekind == RTE_RELATION, owned = false;
			if (ok)
				foreach_ptr(IndexOptInfo, ix, rel->indexlist)
					owned |= sift_agg_index_owned(ix);
			*a = (CoreAArgs) {.b = {ok, ok && (owned || sift_agg_plan_table(&p, planner_rt_fetch(a->s[0], r)->relid))}};
		}
		else if (a->w[0] == 2)
		{
			const Path *ch = (const Path *) a->p[0];
			*a = (CoreAArgs) {.p = {NULL, ch ? ch->pathtarget : NULL, ch ? ch->pathtarget->exprs : NIL}, .i = {a->p[3] ? sift_agg_topn_bound((Node *) a->p[3], (Node *) a->p[4]) : 0}, .s = {ch ? ch->pathtarget->width : 0, ch ? ch->parallel_workers : 0}, .f = {ch ? ch->rows : 0, ch ? ch->total_cost : 0}, .b = {ch && !ch->param_info && !contain_volatile_functions((Node *) ch->pathtarget->exprs), ch && ch->parallel_safe}};
		}
		else if (a->w[0] == 3 || a->w[0] == 4 || a->w[0] == 6)
			a->w[0] == 3 ? (void) (*a = (CoreAArgs) {.w = {0, a->p[0] ? get_pathtarget_sortgroupref((PathTarget *) a->p[0], a->s[0]) : 0, a->p[1] ? ((const SortGroupClause *) a->p[1])->tleSortGroupRef : 0, a->p[1] ? ((const SortGroupClause *) a->p[1])->eqop : 0, a->p[1] ? ((const SortGroupClause *) a->p[1])->sortop : 0}, .s = {0, a->p[2] ? intVal(a->p[2]) : 0}, .b = {a->p[1] && ((const SortGroupClause *) a->p[1])->nulls_first}}) : a->w[0] == 4 ? (void) (a->f[0] = estimate_num_groups((PlannerInfo *) a->p[0], (List *) a->p[1], a->f[0], NULL, NULL)) : (void) (a->p[3] = create_gather_path((PlannerInfo *) a->p[0], (RelOptInfo *) a->p[1], (Path *) a->p[2], ((Path *) a->p[2])->pathtarget, NULL, a->b[0] ? &a->f[0] : NULL));
		else if (a->w[0] == 5)
		{
			CustomPath *cp = (CustomPath *) sift_agg_make_path((RelOptInfo *) a->p[1], &sift_agg_first_path_methods, a->f[0], a->f[0], a->f[1], ((PlannerInfo *) a->p[0])->sort_pathkeys, list_make2(a->p[4], makeInteger(a->s[1])), list_make1(a->p[2]));
			cp->path.pathtarget = ((Path *) a->p[2])->pathtarget, cp->path.parallel_safe = ((Path *) a->p[2])->parallel_safe, cp->path.parallel_workers = a->b[0] ? ((Path *) a->p[2])->parallel_workers : 0;
			sift_path_copy_disabled(&cp->path, (const Path *) a->p[2]);
			a->b[1] ? (sift_agg_force_price(&cp->path), add_path((RelOptInfo *) a->p[1], &cp->path)) : (void) 0;
			a->p[3] = cp;
		}
		else if (a->w[0] == 7)
		{
			CustomScan *cs = makeNode(CustomScan);
			cs->scan.plan.targetlist = (List *) a->p[1], cs->flags = ((CustomPath *) a->p[0])->flags, cs->custom_plans = (List *) a->p[2], cs->custom_scan_tlist = copyObject(((Plan *) linitial((List *) a->p[2]))->targetlist), cs->custom_private = ((CustomPath *) a->p[0])->custom_private, cs->methods = &sift_agg_first_plan_methods, a->p[3] = &cs->scan.plan;
		}
		else if (a->w[0] == 8)
			a->s[0] == 2 ? (void) (*a = (CoreAArgs) {.p = {NULL, NULL, NULL, NULL, ((EState *) a->p[1])->es_query_cxt, ((TupleTableSlot *) a->p[2])->tts_tupleDescriptor, ((ExprContext *) a->p[3])->ecxt_per_tuple_memory}}) : (void) (a->p[1] = a->s[0] == 0 ? (void *) MakeSingleTupleTableSlot((TupleDesc) a->p[0], &TTSOpsMinimalTuple) : (void *) ExecScan((ScanState *) a->p[0], a->b[0] ? sift_ca_first_next : sift_ca_agg_next, ca_recheck));
		else if (a->w[0] == 9)
			a->b[0] = a->s[0] == 0 ? (sift_cscan_rescan((CustomScanState *) a->p[0]), true) : a->s[0] == 1 ? sift_bsort_get_slot((SiftBlockSort *) a->p[0], true, (TupleTableSlot *) a->p[1]) : a->s[0] == 2 ? sift_bsort_next_raw((SiftBlockSort *) a->p[0], (const uint8 **) &a->p[1], &a->w[1]) : a->s[0] == 3 ? (sift_bsort_put_slot((SiftBlockSort *) a->p[0], (TupleTableSlot *) a->p[1]), true) : a->s[0] == 4 ? (sift_bsort_put_raw((SiftBlockSort *) a->p[0], a->u[0], (const uint8 *) a->p[1], a->w[1]), true) : a->s[0] == 5 ? (sift_bsort_finish((SiftBlockSort *) a->p[0]), true) : a->s[0] == 6 ? ((a->p[2] = sift_bsort_begin_raw((MemoryContext) a->p[0], a->u[0], -1, false, true, (SiftBsRawCmp) a->p[1], a->p[3])), true) : ((a->p[3] = sift_bsort_begin_tuple((MemoryContext) a->p[0], (TupleDesc) a->p[1], ((const SiftAggFirstKeys *) a->p[2])->nsort, (AttrNumber *) ((const SiftAggFirstKeys *) a->p[2])->sort_att, (Oid *) ((const SiftAggFirstKeys *) a->p[2])->sort_op, (Oid *) ((const SiftAggFirstKeys *) a->p[2])->sort_coll, (bool *) ((const SiftAggFirstKeys *) a->p[2])->sort_nulls_first, a->u[0], a->i[0], false)), true);
		else
			a->b[0] = a->s[0] == 0 ? ((a->p[3] = sift_agg_first_new((MemoryContext) a->p[0], (TupleDesc) a->p[1], (const SiftAggFirstKeys *) a->p[2], a->u[0])), true) : a->s[0] == 1 ? (sift_agg_first_offer((SiftAggFirst *) a->p[0], (TupleTableSlot *) a->p[1]), true) : sift_agg_first_next((SiftAggFirst *) a->p[0], (TupleTableSlot *) a->p[1]);
	}
}

static void
ca_op_c2(uint32 op, CoreAArgs *a)
{
	if (op == 33)
	{
		Query	   *s = (Query *) a->p[0];
		if (a->w[0] == 0)
		{
			Query		sh = *s;
			const Const *lim = (s->limitOption == LIMIT_OPTION_COUNT && s->limitCount && !s->hasAggs && !s->groupClause && s->sortClause) ? (const Const *) eval_const_expressions(NULL, s->limitCount) : NULL;
			int64		k = (lim && IsA(lim, Const) && !lim->constisnull && lim->consttype == INT8OID) ? DatumGetInt64(lim->constvalue) : 0;
			sh.limitCount = NULL;
			a->u[0] = (k >= 1 && k <= 32 && sift_agg_one_table(&sh) && !rt_fetch(1, s->rtable)->tablesample && !(k == 1 && count_nonjunk_tlist_entries(s->targetList) == 1 && !get_sortgroupclause_tle(linitial(s->sortClause), s->targetList)->resjunk)) ? (uint64) k : 0;
		}
		else if (a->w[0] == 1 || a->w[0] == 3 || a->w[0] == 5 || a->w[0] == 7)
			a->w[0] == 1 ? (void) (a->b[0] = !has_subclass(a->w[1]) && sift_agg_unique_key(a->w[1], 1, 0, a->s[0], (const SiftAggKey *) a->p[1])) : a->w[0] == 3 ? (void) (a->p[1] = makeConst(INT4OID, -1, InvalidOid, 4, Int32GetDatum(a->s[0]), false, true)) : a->w[0] == 5 ? (void) (((RangeTblEntry *) a->p[1])->subquery = (Query *) a->p[2], a->b[0] ? (void) (s->jointree->quals = a->p[3] ? (Node *) make_ands_explicit((List *) a->p[3]) : NULL) : (void) 0) : (void) (s->sortClause = (List *) a->p[1], s->distinctClause = list_copy_head(s->sortClause, a->s[0]), s->windowClause = NIL, s->hasWindowFuncs = false, s->hasDistinctOn = true);
		else if (a->w[0] == 2)
		{
			Oid			lt = InvalidOid, eq = InvalidOid;
			if (a->b[0])
				get_sort_group_operators(a->w[1], true, true, false, &lt, &eq, NULL, NULL), a->w[2] = eq, a->p[2] = a->b[1] ? (void *) sift_agg_add_sort_clause((TargetEntry *) a->p[1], s->targetList, true) : (void *) get_sortgroupref_clause_noerr(a->w[3], (List *) a->p[1]);
			else
			{
				WindowClause *w = makeNode(WindowClause);
				*w = (WindowClause) {.type = T_WindowClause, .partitionClause = s->groupClause, .orderClause = (List *) a->p[1]};
				s->groupClause = s->sortClause = NIL;
				s->limitCount = NULL;
				a->p[2] = w;
			}
		}
		else if (a->w[0] == 4 && a->s[0] == 0)
		{
			RowExpr	   *r = makeNode(RowExpr);
			*r = (RowExpr) {.xpr = {T_RowExpr}, .args = (List *) a->p[1], .row_typeid = RECORDOID, .row_format = COERCE_IMPLICIT_CAST, .location = -1};
			for (int i = 1; i <= list_length(r->args); i++)
				r->colnames = lappend(r->colnames, makeString(psprintf("c%d", i)));
			a->p[2] = r;
		}
		else if (a->w[0] == 4 && a->s[0] == 1)
			*(SubscriptingRef *) (a->p[2] = makeNode(SubscriptingRef)) = (SubscriptingRef) {.xpr = {T_SubscriptingRef}, .refcontainertype = a->w[1], .refelemtype = a->w[2], .refrestype = a->w[1], .reftypmod = -1, .refcollid = a->w[3], .reflowerindexpr = list_make1(makeConst(INT4OID, -1, InvalidOid, 4, Int32GetDatum(1), false, true)), .refupperindexpr = list_make1(makeConst(INT4OID, -1, InvalidOid, 4, Int32GetDatum(a->s[1]), false, true)), .refexpr = (Expr *) a->p[1]};
		else if (a->w[0] == 4 && a->s[0] == 2)
		{
			Expr	   *v = (Expr *) makeVar(a->w[1], (AttrNumber) a->s[1], a->w[2], a->s[2], a->w[3], 0);
			v = a->b[0] ? (Expr *) makeRelabelType(v, a->w[2], a->s[3], a->w[3], COERCE_IMPLICIT_CAST) : v;
			a->p[3] = a->p[1] ? (void) (a->p[5] = makeTargetEntry(a->p[2] ? (Expr *) a->p[2] : v, ((const TargetEntry *) a->p[1])->resno, ((const TargetEntry *) a->p[1])->resname, ((const TargetEntry *) a->p[1])->resjunk), ((TargetEntry *) a->p[5])->ressortgroupref = a->b[1] ? 0 : ((const TargetEntry *) a->p[1])->ressortgroupref), a->p[5] : a->b[2] ? (void *) makeTargetEntry((Expr *) a->p[2], (AttrNumber) a->s[1], (char *) a->p[4], a->b[1]) : (void *) v;
		}
		else if (a->w[0] == 4 && a->s[0] == 3)
		{
			Query	   *g = copyObject(s);
			g->targetList = (List *) a->p[1], g->windowClause = NIL, g->hasWindowFuncs = false, g->hasAggs = true, g->groupClause = list_copy((List *) a->p[3]);
			sift_agg_tlist_add(&g->targetList, (Expr *) a->p[2], pstrdup("a"), false);
			a->p[4] = g;
		}
		else if (a->w[0] == 4 && a->s[0] == 4)
		{
			RangeTblEntry *grte = makeNode(RangeTblEntry), *urte = makeNode(RangeTblEntry);
			RangeTblFunction *rf = makeNode(RangeTblFunction);
			Expr	   *el = (Expr *) a->p[2];
			Oid			et = exprType((Node *) el), ec = exprCollation((Node *) el);
			FuncExpr   *fn = makeFuncExpr(F_UNNEST_ANYARRAY, et, list_make1(makeVar(1, a->s[1] + 1, get_array_type(et), -1, ec, 0)), ec, ec, COERCE_EXPLICIT_CALL);
			Query	   *top;
			int			f = 1;
			*grte = (RangeTblEntry) {.type = T_RangeTblEntry, .rtekind = RTE_SUBQUERY, .subquery = s, .inFromCl = true, .eref = makeAlias("g", lappend((List *) a->p[1], makeString(pstrdup("a"))))};
			fn->funcretset = true, rf->funcexpr = (Node *) fn;
			foreach_ptr(Expr, arg, IsA(el, RowExpr) ? ((RowExpr *) el)->args : list_make1(el))
				rf->funccolcount++, rf->funccolnames = lappend(rf->funccolnames, makeString(psprintf("c%d", f++))), rf->funccoltypes = lappend_oid(rf->funccoltypes, exprType((const Node *) arg)), rf->funccoltypmods = lappend_int(rf->funccoltypmods, IsA(el, RowExpr) ? exprTypmod((const Node *) arg) : -1), rf->funccolcollations = lappend_oid(rf->funccolcollations, exprCollation((const Node *) arg));
			*urte = (RangeTblEntry) {.type = T_RangeTblEntry, .rtekind = RTE_FUNCTION, .functions = list_make1(rf), .funcordinality = a->b[0], .lateral = true, .inFromCl = true, .eref = makeAlias("u", a->b[0] ? lappend(list_copy(rf->funccolnames), makeString(pstrdup("rn"))) : list_copy(rf->funccolnames))};
			top = sift_agg_make_query(list_make2(grte, urte), NIL, list_make2(sift_agg_rtr(1), sift_agg_rtr(2)), NULL, NIL);
			top->targetList = (List *) a->p[3], top->windowClause = a->b[0] ? NIL : list_make1(copyObject(a->p[4])), top->hasWindowFuncs = !a->b[0], a->p[5] = top;
		}
		else if (a->w[0] == 4)
		{
			if (a->b[1])
			{
				TargetEntry *te = copyObject(get_sortgroupclause_tle((SortGroupClause *) a->p[1], s->targetList));
				te->resno = (AttrNumber) a->s[1];
				te->resjunk = a->b[2];
				a->b[2] ? (void) (te->ressortgroupref = ((SortGroupClause *) a->p[2])->tleSortGroupRef = a->w[1]) : (void) (te->resname = psprintf("k%d", a->s[1]));
				*a = (CoreAArgs) {.p = {NULL, NULL, NULL, te, a->b[2] ? NULL : makeString(te->resname)}};
			}
			else
				a->b[0] ? sift_agg_cut_mark((Aggref *) a->p[1], (SiftCut) {(SiftCutKind) a->w[1], a->s[1]}) : (void) (a->p[3] = a->b[2] ? (void *) sift_agg_arg_list(copyObject(a->p[1])) : (void *) ((RowExpr *) a->p[1])->args);
		}
		else
		{
			TargetEntry *te = (TargetEntry *) a->p[1];
			Expr	   *val = linitial(((WindowFunc *) te->expr)->args);
			int32		mod = exprTypmod((Node *) te->expr);
			Oid			coll = exprCollation((Node *) te->expr);
			te->expr = exprTypmod((Node *) val) == mod && exprCollation((Node *) val) == coll ? val : (Expr *) makeRelabelType(val, exprType((Node *) te->expr), mod, coll, COERCE_IMPLICIT_CAST);
		}
	}
	else if (op == 34)
	{
		SiftAggGroup *g = (SiftAggGroup *) a->p[0];
		AggSet	   *set = (AggSet *) a->p[1];
		if (a->w[0] == 2)
		{
			uint32		r;
			AGG_FOR_EACH_ROW((const uint64 *) a->p[3], (uint16) a->w[1], r)
				agg_gen_fold(g->gen, a->s[0], (AggAcc *) a->p[1], (SiftVec *const *) a->p[2], (uint16) r);
		}
		else if (a->w[0] == 8)
		{
			GroupAccFn	fn = a->b[0] ? group_raise_overflow : group_acc_may_overflow;
			a->b[1] = a->b[2] ? group_bulk_any(g, fn) : set->nk == 0 ? (set->plain_row && fn(g, set->mask, set->plain)) : set->cmp ? group_compact_any(g, set, fn) : group_ht_any(g, set->mask, (const SiftSaltedHT *) (a->p[2] ? a->p[2] : &set->ht), fn);
		}
		else if (a->w[0] <= 11)
			a->w[0] == 1 ? (a->b[0] ? sift_agg_wide_overflow() : float_overflow_error()) : a->w[0] == 3 ? agg_gen_combine(g->gen, a->s[0], (AggAcc *) a->p[1], (const AggAcc *) a->p[2]) : a->w[0] == 4 ? (set->shape = (SiftRadixShape) {.wide_key = set->wide, .inline_ext = g->spec->naggs <= 1, .ext_stride = g->stride, .ext_dist_off = g->dist_off, .ctx = g, .init = ca_shape_init, .merge = sift_ca_shape_merge}, set->nk == 0 ? (void) (set->plain = palloc0(Max(g->spec->naggs, 1) * sizeof(AggAcc))) : sift_rec_table_init(&set->ht, 64, &set->shape)) : a->w[0] == 5 ? (group_dist_init(g), group_filter_init(g), sift_hbytes_init(&g->kbuf, g->cx)) : a->w[0] == 6 ? (void) (g->gen = agg_gen_new((const SiftAggSpec *) a->p[2], g->cx, g->budget)) : a->w[0] == 7 ? (a->b[0] ? agg_gen_finish(g->gen, g) : (group_bulk_settle(g), group_sets_settle(g))) : a->w[0] == 9 ? (a->b[0] ? (void) (a->b[1] = group_bulk_next(g, (Datum *) a->p[2], (bool *) a->p[3])) : (void) (a->p[4] = (void *) (set->cmp ? group_compact_next(g, set, (Datum *) a->p[2], (bool *) a->p[3]) : group_tlht_next(g, set, (Datum *) a->p[2], (bool *) a->p[3])))) : a->w[0] == 10 ? (a->b[1] ? (void) (a->u[0] = (uint64) group_agg_datum(g, (const SiftAggCall *) a->p[2], (const AggAcc *) a->p[3], a->w[1], &a->b[0])) : group_key_datums(g, set, (const SiftSaltedHT *) a->p[4], (const SiftAggSlot64 *) a->p[5], (Datum *) a->p[2], (bool *) a->p[3], AGG_KEYS_ALL)) : (a->b[0] ? agg_gen_free(g->gen) : agg_gen_unbound(g->gen));
		else if (a->w[0] <= 14)
			a->w[0] == 12 ? (a->b[0] ? sift_rec_flush_ht((const SiftSaltedHT *) a->p[0], (const SiftRadixShape *) a->p[1], (SiftRecBuf *) a->p[2], (SiftRecPut) a->p[3], a->p[4]) : sift_rec_distinct_count((SiftRecMerge *) a->p[0], (SiftAggSlot64 *) a->p[1], a->u[0])) : a->w[0] == 13 ? (a->b[0] ? sift_rec_table_init((SiftSaltedHT *) a->p[0], a->w[1], (const SiftRadixShape *) a->p[1]) : a->b[1] ? sift_rec_merge((SiftRecMerge *) a->p[0], (const uint8 *) a->p[1]) : (void) (a->p[2] = sift_rec_merge_state((SiftRecMerge *) a->p[0], (const uint8 *) a->p[1]))) : (a->b[0] ? (((const SiftRadixShape *) a->p[0])->part_begin ? ((const SiftRadixShape *) a->p[0])->part_begin((const SiftRadixShape *) a->p[0]) : (void) 0) : (void) (a->u[0] = ((const SiftRadixShape *) a->p[0])->held ? ((const SiftRadixShape *) a->p[0])->held((const SiftRadixShape *) a->p[0]) : 0));
		else if (a->w[0] == 15)
			a->s[0] == 0 ? (void) (a->b[0] = group_compact_batch(g, set, (const SiftBatchSel *) a->p[2], (SiftVec *const *) a->p[3], (SiftVec *const *) a->p[4])) : a->s[0] == 1 ? group_gid_fold_slice(g, set, (uint16) a->w[1], (SiftVec *const *) a->p[2]) : a->s[0] == 2 ? sift_hbytes_put((SiftHugeBytes *) a->p[0], a->p[1], a->w[1]) : a->s[0] == 3 ? (void) (a->p[2] = sift_hbytes_room((SiftHugeBytes *) a->p[0], (Size) a->u[0])) : a->s[0] == 4 ? sift_agg_budget_init((SiftAggBudget *) a->p[0], a->u[0]) : sift_agg_budget_update((SiftAggBudget *) a->p[0], (SiftAggMemComp) a->w[1], (uint64 *) a->p[1], a->u[0]);
		else
			a->s[0] == 0 ? (void) (a->p[3] = sift_ht_upsert_wide_lazy(&set->ht, a->u[0], a->p[2], a->w[1], a->b[0], &a->b[1])) : a->s[0] == 1 ? sift_ht_reserve_batch(&set->ht, a->w[1]) : a->s[0] == 2 ? (set->tlht ? sift_tlht_upsert_batch(set->tlht, g->hash, g->ikey, (uint16) a->w[1], g->slots) : sift_ht_upsert_batch(&set->ht, g->hash, g->ikey, (uint16) a->w[1], g->slots)) : a->s[0] == 3 ? sift_str_batch_upsert(&set->ht, (const SiftVec *) a->p[2], g->sel, (uint16) a->w[1], g->hash, g->slots) : a->s[0] == 4 ? sift_ht_presize(&set->ht, a->w[1]) : a->s[0] == 5 ? sift_wide_batch_init(&g->wb, g->cx, (uint16) a->w[1]) : a->s[0] == 6 ? (void) (a->b[0] = sift_wide_dict_upsert(&g->wb, g->cx, &set->ht, set->kidx, set->nk, (SiftVec *const *) a->p[2], g->sel, (uint16) a->w[1], g->hash, g->slots)) : (sift_wide_batch_build(&g->wb, set->kidx, set->nk, (SiftVec *const *) a->p[2], g->sel, (uint16) a->w[1]), sift_wide_batch_upsert(&set->ht, &g->wb, (uint16) a->w[1], g->slots));
	}
	else if (op == 35)
	{
		SiftAggState *st = (SiftAggState *) a->p[0];
		ExprContext *ecx = st->css.ss.ps.ps_ExprContext;
		SiftAggScanSrc *src = (a->w[0] == 2 || a->w[0] == 4 || a->w[0] == 5) ? &st->sources[a->s[0]] : NULL;
		if (a->w[0] == 0)
			*a = (CoreAArgs) {.p = {NULL, st->css.ss.ps.plan, st->css.ss.ps.state, st->css.ss.ss_ScanTupleSlot, ecx, st->css.custom_ps, st->css.ss.ps.qual}, .b = {probed_dim_init_depth == 0}};
		else if (a->w[0] == 1)
		{
			SIFT_TEST_GATE(sift_test_par_gate && IsParallelWorker(), 10);
			st->eflags = a->s[0], sift_agg_budget_init(&st->budget, a->u[0]), st->exec_budget = &st->budget, st->dict_shared0[0] = (int64) a->u[1], st->dict_shared0[1] = (int64) a->u[2], a->p[2] = st->spec = sift_agg_spec_unpack(((const CustomScan *) st->css.ss.ps.plan)->custom_private, ((EState *) a->p[1])->es_param_list_info), a->p[3] = st->skip = ExecInitExpr((Expr *) st->spec->skip, &st->css.ss.ps), sift_agg_part_prune_exec(st->spec, &st->css.ss.ps, a->s[0]);
		}
		else if (a->w[0] == 2)
		{
			src->index = a->b[0] ? NULL : index_open(a->w[1], AccessShareLock), src->heap = table_open(a->b[0] ? a->w[1] : src->index->rd_index->indrelid, AccessShareLock), src->ops = a->b[0] ? sift_store_ops_require(a->w[1], true) : sift_store_ops_for_oid(a->w[1], false);
			if (!src->ops)
				ereport(ERROR, (errcode(ERRCODE_T_R_SERIALIZATION_FAILURE), errmsg("sift index \"%s\" left service after the statement was planned; the statement must be planned again", RelationGetRelationName(src->index ? src->index : src->heap)), errhint("Run the statement again: it is planned without the index.")));
		}
		else if (a->w[0] == 3)
		{
			Plan	   *pl = (Plan *) a->p[2];
			if (a->b[0] && !pl->parallel_aware)
			{
				probed_dim_init_depth++;
				PG_TRY();
				{
					a->p[3] = ExecInitNode(pl, (EState *) a->p[1], a->s[0]);
				}
				PG_FINALLY();
				{
					probed_dim_init_depth--;
				}
				PG_END_TRY();
			}
			else
				a->p[3] = ExecInitNode(pl, (EState *) a->p[1], a->s[0]);
		}
		else if (a->w[0] == 4 && a->b[1])
		{
			ExecIndexEvalRuntimeKeys(ecx, src->rtkeys, src->nrt);
			for (int i = 0; i < src->nrt; i++)
			{
				ScanKey		sk = src->rtkeys[i].scan_key;
				int16		tl;
				bool		bv;
				if (!(sk->sk_flags & SK_ISNULL))
					get_typlenbyval(exprType((Node *) src->rtkeys[i].key_expr->expr), &tl, &bv), sk->sk_argument = bv ? sk->sk_argument : datumCopy(sk->sk_argument, false, tl);
			}
		}
		else if (a->w[0] == 4)
			a->b[0] ? (src->spec = sift_agg_spec_of_source(st->spec, a->s[0]), a->b[2] = sift_agg_qual_specialize_optional(unconstify(SiftAggSpec *, src->spec), src->index, src->spec == st->spec), src->index ? (sift_agg_qual_scankeys(&st->css.ss.ps, src->spec->jsonqual, src->index, src->spec->indexqual, 0, &src->keys, &src->nkeys, &src->rtkeys, &src->nrt), (void) (src->router = sift_agg_scope_router(src->spec))) : src->ops->zone ? (void) (src->quals = src->ops->zone->compile_quals(src->heap, src->spec->indexqual, src->spec->jsonqual, ((EState *) a->p[1])->es_query_cxt)) : (void) 0) : a->b[3] ? (void) (src->router = sift_agg_scope_router(src->spec)) : (!src->index && src->ops->zone) ? src->ops->zone->bind_quals(src->heap, src->quals, ecx) : (void) 0;
		else if (a->w[0] == 5 && a->s[1] == 0)
		{
			SiftAggText *tx = exec_text_begin(st);
			ScanKey		ks = src->keys;
			int			nk = (src->spec->ext && src->spec->ext->unnest) ? 0 : src->nkeys;
			ks = a->p[2] && src->index ? sift_agg_star_scan_keys((SiftAggStarRun *) a->p[2], src->index, ks, nk, src->ops->zone->in_keys_max, &nk) : ks;
			src->ops->order->scan_rows(src->spec, st->rows, st->group, (SiftAggStarRun *) a->p[2], src->heap, src->index, ks, nk, src->quals, ((EState *) a->p[1])->es_snapshot, src->router, &st->stats, tx ? sift_agg_text_chunk : NULL, tx, &src->keep);
			exec_text_end(tx);
		}
		else if (a->w[0] == 5 && a->s[1] == 4)
		{
			int			nk;
			ScanKey		ks = sift_agg_fuse_prep_pass((SiftAggFuseCohort *) a->p[2], (SiftAggScanArm *) a->p[3], &st->css.ss.ps, st->spec->nparts > 0 ? ((EState *) a->p[1])->es_query_cxt : st->rcx, src, st->spec->nparts > 0, &nk);
			src->ops->zone->scan_arms((SiftAggFuseCohort *) a->p[2], (SiftAggScanArm *) a->p[3], src->heap, src->index, ks, nk, ((EState *) a->p[1])->es_snapshot);
		}
		else if (a->w[0] == 5)
			a->s[1] == 1 ? (src->fetch = a->b[0] ? (src->fetch ? table_index_fetch_end(src->fetch) : (void) 0, src->fetch_slot ? ExecDropSingleTupleTableSlot(src->fetch_slot) : (void) 0, (IndexFetchTableData *) NULL) : sift_table_index_fetch_begin(src->heap), (void) (src->fetch_slot = a->b[0] ? NULL : table_slot_create(src->heap, NULL))) : a->s[1] == 2 ? (src->keep.state ? src->ops->order->rows_end(&src->keep) : (void) 0, src->heap ? table_close(src->heap, AccessShareLock) : (void) 0, src->index ? index_close(src->index, AccessShareLock) : (void) 0) : a->s[1] == 3 ? src->ops->jsonb->unnest_arms((SiftAggFuseCohort *) a->p[2], (SiftAggScanArm *) a->p[3], src->heap, src->index, ((EState *) a->p[1])->es_snapshot, (bool *) a->p[4]) : (void) (a->b[0] = src->ops->jsonb->paths_exact(src->index ? src->index : src->heap, !src->index, (const Bitmapset *) a->p[1]));
		else if (a->w[0] == 6)
			a->s[0] == 0 ? (a->b[0] ? exec_agg_use_postgres(st) : exec_agg_enter_sources(st, (EState *) a->p[1])) : a->s[0] == 1 ? (a->b[0] ? sift_agg_scope_route_begin(st->spec, &st->css.ss.ps, a->s[1]) : sift_agg_marker_begin(st->spec, (EState *) a->p[1], a->s[1])) : a->s[0] == 2 ? (void) (st->star = sift_agg_star_begin(st->spec->ext, (PlanState **) a->p[2], &st->css, a->b[0] ? (SiftAggFirstRow *) memcpy(palloc0(sizeof(SiftAggFirstRow)), &(SiftAggFirstRow) {.ps = &st->css.ss.ps, .heap = st->sources[0].heap}, sizeof(SiftAggFirstRow)) : NULL, ((EState *) a->p[1])->es_query_cxt), st->nsources == 1 ? sift_agg_star_fact(st->star, st->spec, &(SiftAggFoundFact) {st->sources[0].ops, st->sources[0].heap, st->sources[0].index, ((EState *) a->p[1])->es_snapshot}, &st->sources[0]) : (void) 0) : a->s[0] == 3 ? (a->b[0] ? (void) (st->par = sift_agg_par_node_begin(st->spec, st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, st->sources, st->nsources, st->star, ((EState *) a->p[1])->es_snapshot, ((EState *) a->p[1])->es_query_cxt, ecx->ecxt_per_tuple_memory)) : (void) 0, sift_batch_register((EState *) a->p[1], &st->css.ss.ps, "SiftAgg", sift_ca_agg_batch_next, NULL, st)) : a->s[0] == 4 ? (void) (a->b[0] = sift_agg_fuse_arm_ok(st->spec, st->sources, st->nsources, &st->css.ss.ps, st->eflags, (uint8 *) &a->w[1])) : a->s[0] == 5 ? (sift_agg_fuse_describe(&st->arm, st->sources[0].index ? st->sources[0].index : st->sources[0].heap, !st->sources[0].index, st->sources[0].spec), sift_agg_fuse_arm_add((EState *) a->p[1], &st->arm)) : a->s[0] == 6 ? (void) (a->b[0] = a->b[1] ? sift_agg_fuse_keep((SiftAggFuseCohort *) a->p[1], (Bitmapset *) a->p[2]) : exec_agg_path_avgs_ok(st, ((EState *) a->p[1])->es_snapshot)) : a->s[0] == 7 ? (void) (a->p[2] = sift_agg_fuse_lead((EState *) a->p[1], &st->arm, false, st->explain_only)) : a->s[0] == 8 ? (void) (a->w[1] = st->spec->topk_count ? sift_agg_rows_given_k(st->spec->topk_count, ecx) : 0, a->i[0] = st->spec->rows ? sift_agg_offset_value(st->skip, ecx) : 0) : a->s[0] == 9 ? (a->b[0] ? (void) (st->group = sift_agg_rows_totals_new(st->gcx, st->spec)) : a->b[1] ? sift_agg_par_node_rows(st->par, st->rows, &st->stats) : (void) (st->rows = sift_agg_rows_new(st->gcx, st->spec))) : (void) (st->row_batch = sift_agg_row_batch_new(st->gcx, st->spec, ((CustomScan *) st->css.ss.ps.plan)->custom_scan_tlist, (EState *) a->p[1]));
		else if (a->w[0] == 7)
			a->s[0] == 0 ? (void) (a->s[1] = (int32) sift_agg_star_open(st->star, a->w[1], 1)) : a->s[0] == 1 ? (a->b[0] ? sift_agg_scope_route_bind_star(st->spec, st->sources, st->nsources, st->star, ((EState *) a->p[1])->es_snapshot, ((EState *) a->p[1])->es_query_cxt) : sift_agg_scope_route_clear_star(st->spec, st->sources, st->nsources)) : a->s[0] == 2 ? (a->b[0] ? exec_star_finish(st) : exec_agg_scan(st, ((EState *) a->p[1])->es_snapshot)) : a->s[0] == 3 ? (a->b[0] ? (st->topk = sift_agg_topk_run_new(st->gcx, st->spec, st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor), sift_agg_topk_run_groups(st->topk, st->group, st->css.ss.ps.qual, ecx, st->css.ss.ss_ScanTupleSlot)) : (void) (st->sweep = sift_agg_order_sweep(st->spec, st->sources, st->nsources, ((EState *) a->p[1])->es_snapshot, &st->stats, st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor))) : a->s[0] == 4 ? (void) (a->u[0] = (uint64) sift_agg_par_node_estimate(st->par, (ParallelContext *) a->p[1])) : a->s[0] == 5 ? (void) (a->b[0] = a->b[1] ? sift_agg_par_node_next(st->par, ((TupleTableSlot *) a->p[1])->tts_values, ((TupleTableSlot *) a->p[1])->tts_isnull) : a->b[2] ? exec_next_part(st) : sift_agg_row_batch_next(st->row_batch, st->rows, st->spec, st->sources, st->totals, st->totals_null, ((CustomScan *) st->css.ss.ps.plan)->custom_scan_tlist, st->css.ss.ps.state->es_snapshot, &st->stats, (TupleTableSlot *) a->p[1])) : a->s[0] == 6 ? (void) (a->b[0] = a->b[1] ? (st->order = sift_agg_order_run(st->gcx, st->spec, (TupleTableSlot *) a->p[1], st->sweep, sift_ca_agg_group_next, st), true) : a->b[2] ? sift_agg_topk_run_next(st->topk, ((TupleTableSlot *) a->p[1])->tts_values, ((TupleTableSlot *) a->p[1])->tts_isnull) : sift_agg_order_next(st->order, (TupleTableSlot *) a->p[1])) : a->s[0] == 7 ? (void) (a->p[2] = (a->p[3] = ExecProcNode(st->fallback)) && !TupIsNull((TupleTableSlot *) a->p[3]) ? ExecCopySlot(st->css.ss.ps.ps_ProjInfo ? st->css.ss.ps.ps_ProjInfo->pi_state.resultslot : st->css.ss.ss_ScanTupleSlot, (TupleTableSlot *) a->p[3]) : NULL) : a->s[0] == 8 ? (a->b[0] ? sift_agg_rescan_child(&st->css.ss.ps, st->pg_fallback) : a->b[1] ? ExecEndNode((PlanState *) a->p[1]) : a->b[2] ? (void) (a->p[2] = ExecProcNode((PlanState *) a->p[1])) : sift_pipe_batch_append_slot((SiftPipeBatch *) a->p[1], (TupleTableSlot *) a->p[2])) : (a->b[0] ? sift_agg_par_node_end(st->par) : a->b[1] ? sift_agg_order_end(st->order) : sift_agg_row_batch_end(st->row_batch));
		else if (a->w[0] == 8)
			a->s[0] == 0 ? (void) (a->b[0] = sift_agg_par_node_attached(st->par)) : a->s[0] == 1 ? sift_agg_par_node_summary(st->par, (SiftAggParSummary *) a->p[1]) : a->s[0] == 2 ? sift_agg_par_node_set_alone(st->par, a->b[0]) : a->s[0] == 3 ? (sift_agg_star_set_budget(st->star, (SiftAggBudget *) a->p[1]), (void) (a->b[0] = sift_agg_star_one_pass(st->star))) : a->s[0] == 4 ? (a->b[0] ? sift_agg_star_close(st->star) : sift_agg_star_cache(st->star, &a->w[1], &a->w[2])) : a->s[0] == 5 ? (a->b[0] ? sift_agg_fuse_detach(&st->arm) : (void) (a->u[0] = sift_agg_fuse_parts_sig(st->spec, st->nsources))) : a->s[0] == 6 ? (void) (a->b[0] = a->b[1] ? sift_agg_fuse_const_params((EState *) a->p[1], st->css.ss.ps.plan) : a->b[2] ? sift_agg_fuse_same_parts(st->spec, st->nsources, ((SiftAggState *) a->p[1])->spec, ((SiftAggState *) a->p[1])->nsources) : sift_agg_scope_routers_equal(&((SiftAggState *) a->p[1])->sources[0], &st->sources[0])) : a->s[0] == 7 ? sift_agg_gpu_end(&st->gpu) : a->s[0] == 8 ? (sift_agg_rows_finish(st->rows), sift_agg_rows_skip(st->rows, a->i[0])) : (void) (a->b[0] = sift_agg_rows_next(st->rows, &a->w[1], &a->u[0]));
		else if (a->w[0] == 9)
		{
			if (a->s[0] == 10)
			{
				const Plan *pl = st->css.ss.ps.plan;
				const PlannedStmt *ps = st->css.ss.ps.state ? st->css.ss.ps.state->es_plannedstmt : NULL;
				bool		ok = true;
				for (int k = 0; ok && k < st->nsources; k++)
					ok = st->sources[k].ops->zone && st->sources[k].ops->zone->scan_arms && (st->sources[k].index || st->sources[k].ops->zone->table_json || !agg_node_has_extern_param((Node *) st->sources[k].spec->indexqual));
				*a = (CoreAArgs) {.p = {NULL, st->spec}, .s = {0, st->nsources}, .b = {ps && ps->planTree == pl && !ps->subplans && !pl->initPlan && !pl->lefttree && !pl->righttree && !((const CustomScan *) pl)->custom_plans, st->nsources > 0 && st->sources[0].ops->jsonb && st->sources[0].ops->jsonb->unnest_arms, st->star != NULL, ok}};
			}
			else if (a->s[0] == 11)
				st->explain_only = (a->s[1] & EXEC_FLAG_EXPLAIN_ONLY) != 0, st->arm = (SiftAggFuseArm) {.owner = st, .indexoid = st->spec->relid, .is_table = sift_agg_spec_part_is_table(st->spec, 0), .nparts = st->spec->nparts, .parts_sig = a->u[0], .snap = ((EState *) a->p[1])->es_snapshot, .scan_sig = a->u[1], .parallel = st->css.ss.ps.plan->parallel_aware, .param_exec = st->css.ss.ps.plan->extParam && a->b[0], .unnest = st->spec->ext && st->spec->ext->unnest, .raise_mask = (uint8) a->w[1]};
			else if (a->s[0] == 16)
				st->path_avgs ? (st->fallback = NULL, st->path_avgs_checked = false) : false, st->rows = NULL, st->gpu = (SiftAggGpu) {0}, st->part_at = 0, st->ran = false, st->star_passes = 0, st->star_shared = 0, st->star_multipass = false, st->topk = NULL, st->order = NULL, st->sweep = NULL, st->stats = (SiftAggScanStats) {0}, st->arm.cohort = NULL, st->arm.detached = true;
			else if (a->s[0] <= 5)
				a->s[0] == 0 ? (void) (*a = (CoreAArgs) {.p = {NULL, st->spec, st->fallback, st->par, st->exec_budget, st->star, st->sweep, st->pg_fallback}, .s = {st->nsources, st->eflags, st->path_avgs}, .b = {st->ran, st->route_deferred, st->arm.detached, st->css.ss.ps.plan->parallel_aware, st->arm.owner != NULL}}) : a->s[0] == 1 ? (void) (*a = (CoreAArgs) {.p = {NULL, st->par, st->topk, st->rows, st->order, st->row_batch, st->group}, .s = {0, st->nsources}}) : a->s[0] == 2 ? (a->p[1] = st->gcx, a->p[2] = st->rcx, st->gcx = st->rcx = NULL, st->group = NULL, (void) (st->row_batch = NULL)) : a->s[0] == 3 ? (void) (*a = (CoreAArgs) {.p = {NULL, st->spec, st->rtkeys_cx, st->css.ss.ps.state->es_query_cxt}, .s = {0, st->nsources}}) : a->s[0] == 4 ? (void) (*a = (CoreAArgs) {.p = {NULL, (void *) st->sources[a->s[1]].spec}, .s = {0, 0, st->sources[a->s[1]].nrt}}) : (void) (st->rtkeys_cx = (MemoryContext) a->p[1]);
			else if (a->s[0] <= 14)
				a->s[0] == 6 ? (st->nsources = a->s[1], st->sources = palloc0(sizeof(SiftAggScanSrc) * Max(st->nsources, 1)), (void) (a->p[1] = st->spec)) : a->s[0] == 7 ? (void) (st->source_entered = true) : a->s[0] == 8 ? (void) (a->b[1] = a->b[0] && st->spec->route && st->spec->route->keys ? (st->route_deferred = true) : false) : a->s[0] == 9 ? (void) (st->path_avgs = a->s[1]) : a->s[0] == 12 ? (st->ran = true, st->rcx = (MemoryContext) a->p[1], (void) (st->gcx = (MemoryContext) a->p[2])) : a->s[0] == 13 ? (st->sources[a->s[1]].keep.cx = ((EState *) a->p[1])->es_query_cxt, (void) (a->b[0] = sift_agg_spec_rows_fetch(st->spec))) : (void) (*a = (CoreAArgs) {.p = {NULL, st->group, st->spec, st->gcx}, .u = {st->stats.rows_skipped}, .b = {sift_agg_spec_rows_fetch(st->spec) || sift_agg_spec_rows_dim_fetch(st->spec)}});
			else
				a->s[0] == 15 ? (st->totals = (Datum *) a->p[1], (void) (st->totals_null = (bool *) a->p[2])) : a->s[0] == 17 ? (void) (*a = (CoreAArgs) {.p = {NULL, NULL, ((TupleTableSlot *) a->p[1])->tts_values, ((TupleTableSlot *) a->p[1])->tts_isnull, st->group, st->totals, st->totals_null}}) : a->s[0] == 18 ? (void) (st->route_deferred = false) : (void) (*a = (CoreAArgs) {.p = {NULL, &st->stats}, .b = {st->ran}});
		}
		else
		{
			SiftAggFuseCohort *c = (SiftAggFuseCohort *) a->p[1];
			a->s[0] == 0 ? (void) (*a = (CoreAArgs) {.p = {NULL, NULL, &c->budget}, .s = {0, c->narms}, .b = {st->spec->ext && st->spec->ext->unnest}}) : a->s[0] == 1 ? (void) (a->p[2] = c->arms[a->s[1]]->owner) : a->s[0] == 2 ? (st->gcx = a->p[2] ? (MemoryContext) a->p[2] : st->gcx, st->exec_budget = a->p[3] ? (SiftAggBudget *) a->p[3] : st->exec_budget, st->group = a->p[4] ? (SiftAggGroup *) a->p[4] : st->group, (void) (st->ran = true)) : (void) (c->ran = true);
		}
	}
}

SiftStatus
sift_ca_op(uint32 op, CoreAArgs *a, SiftErrBuf *err)
{
	SiftStatus	st;
	SIFT_HOST_TRY(err, st)
	{
		op < 20 ? ca_op_a(op, a) : op < 30 ? ca_op_b(op, a) : op < 33 ? ca_op_c1(op, a) : ca_op_c2(op, a);
	}
	SIFT_HOST_CATCH();
	return st;
}
