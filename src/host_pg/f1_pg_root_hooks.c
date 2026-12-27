/*
 * src/host_pg/f1_pg_root_hooks.c - Thin SIFT_HOST_TRY-guarded PG C-API leaf functions,
 * callback trampolines, and globals for Format 1 root hooks (hooks_a/b/rk).
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "access/relscan.h"
#include "catalog/indexing.h"
#include "catalog/partition.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_statistic.h"
#include "catalog/pg_trigger.h"
#include "common/hashfn.h"
#include "nodes/parsenodes.h"
#include "parser/parsetree.h"
#include "storage/lwlock.h"
#include "storage/procarray.h"
#include "tcop/pquery.h"
#include "utils/array.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "col/am/ffi.h"
#include "col/api/predicate.h"
#include "col/ffi.h"
#include "col/f1/conn/conn.h"
#include "col/f1/maint/int.h"
#include "col/hll.h"
#include "core/bounds.h"
#include "core/cachebudget.h"
#include "core/ffi.h"
#include "core/f1/dirchain/dirchain.h"
#include "core/maint/ffi.h"
#include "core/ring.h"
#include "table/f1/ffi.h"
#ifdef SIFT_TESTING
extern Datum sift_rs_test_col_sections(PG_FUNCTION_ARGS);
PG_FUNCTION_INFO_V1(sift_test_col_sections);
PGDLLEXPORT Datum sift_test_col_sections(PG_FUNCTION_ARGS) { return sift_rs_test_col_sections(fcinfo); }
bool		sift_test_col_rel_inval = false;
bool		sift_test_col_net = true;
bool		sift_test_no_supersede = false;
bool		sift_test_tombs_at_once = false;
bool		sift_test_supersede_scan = false;
void
sift_col_rel_poison(SiftColRel *r)
{
	if (r->f1)
		memset(r->f1, 0x7f, sizeof(*r->f1));
	memset(r, 0x7f, sizeof(*r));
}
#endif
static SiftRing made_ring;
uint32_t sift_r3_f1_made_ring_slot(void) { return SIFT_RING_SLOT(made_ring, 8); }
typedef struct VfyShell
{
	SiftErrCtx	errctx;
	Snapshot	snapshot;
	SiftDirSnapshot *snap;
	const SiftSegEntry *seg;
	MemoryContext cxt;
	ResourceOwner owner;
	void	   *rs_ctx;
} VfyShell;
typedef struct R3LogPin
{
	MemoryContextCallback cb;
	Oid			relid;
} R3LogPin;
typedef struct TombFlushArg
{
	Relation	index;
	const SiftTomb *ents;
	int			n;
} TombFlushArg;
typedef struct DropCbCtx
{
	IndexBulkDeleteCallback cb;
	void	   *state;
	void	   *rs_ctx;
} DropCbCtx;
static SnapshotData f1a3_probe_snap;
static SnapshotData f1a3_dirty_snap;
extern uint64 sift_rs_f1a3_cb(uint32 id, void *a, void *b, void *c, void *d, uint64 u);
extern SiftStatus sift_rs_f1a3_cb_try(uint32 id, void *a, void *b, void *c, void *d, uint64 u, uint64 *out, SiftErrBuf *err);
void
sift_col_make_row(SiftColRel *r, ItemPointer tid, const Datum *values, const bool *isnull, SiftColRow *row, MemoryContext mcxt)
{
	MemoryContext old = MemoryContextSwitchTo(mcxt);
	const SiftColSchema *sc = r->schema;
	int			ncols = sc->ncols;
	row->tid = *tid;
	row->ncols = ncols;
	row->val = palloc0(ncols * sizeof(SiftColValue));
	row->elem = palloc0(ncols * sizeof(SiftColValue *));
	for (int a = 1; a <= r->natts; a++)
	{
		const SiftColDef *def = &sc->cols[r->first[a]];
		if (r->json[a])
			continue;
		if (isnull[a - 1])
			for (int k = 0; k < r->nleaves[a]; k++)
				row->val[def->id + k].isnull = true;
		else
			sift_col_datum_values_att(def, r->attlen[a], r->attbyval[a], values[a - 1], r->name[a], &row->val[def->id]);
	}
	if (r->shred)
		sift_col_shred_row_rc(r->shred, values, isnull, row, r->first, mcxt, NULL);
	for (int k = r->derived_first; k < ncols; k++)
		row->val[k].isnull = true;
	MemoryContextSwitchTo(old);
}
static uint64
f1a3_cb_call(uint32 id, void *a, void *b, void *c, void *d, uint64 u)
{
	uint64		out = 0;
	SIFT_RS_CALL(NULL, sift_rs_f1a3_cb_try(id, a, b, c, d, u, &out, &_sift_eb));
	return out;
}
static void f1a3_batch_xact_cb(XactEvent ev, void *a pg_attribute_unused()) { (void) f1a3_cb_call(0, NULL, NULL, NULL, NULL, (uint64) ev); }
static void f1a3_batch_subxact_cb(SubXactEvent ev, SubTransactionId s pg_attribute_unused(), SubTransactionId p pg_attribute_unused(), void *a pg_attribute_unused()) { (void) f1a3_cb_call(1, NULL, NULL, NULL, NULL, (uint64) ev); }
static void f1a3_stmt_done_cb(void *a) { (void) sift_rs_f1a3_cb(2, NULL, NULL, NULL, NULL, *(uint64 *) a); }
static void f1a3_rc_inval_cb(Datum a pg_attribute_unused(), int c pg_attribute_unused(), uint32 h pg_attribute_unused()) { (void) sift_rs_f1a3_cb(3, NULL, NULL, NULL, NULL, 0); }
static uint64 f1a3_rc_oldest_cb(void *c pg_attribute_unused()) { return sift_rs_f1a3_cb(4, NULL, NULL, NULL, NULL, 0); }
static bool f1a3_rc_evict_one_cb(void *c pg_attribute_unused()) { return sift_rs_f1a3_cb(5, NULL, NULL, NULL, NULL, 0) != 0; }
static void f1a3_rc_evict_all_cb(void *c pg_attribute_unused()) { (void) sift_rs_f1a3_cb(6, NULL, NULL, NULL, NULL, 0); }
static void f1a3_tl_inval_cb(Datum a pg_attribute_unused(), int c pg_attribute_unused(), uint32 h) { (void) sift_rs_f1a3_cb(7, NULL, NULL, NULL, NULL, h); }
static void f1a3_tl_xact_cb(XactEvent e, void *a pg_attribute_unused()) { (void) sift_rs_f1a3_cb(8, NULL, NULL, NULL, NULL, (uint64) e); }
static uint64 f1a3_tl_oldest_cb(void *c pg_attribute_unused()) { return sift_rs_f1a3_cb(9, NULL, NULL, NULL, NULL, 0); }
static bool f1a3_tl_evict_one_cb(void *c pg_attribute_unused()) { return sift_rs_f1a3_cb(10, NULL, NULL, NULL, NULL, 0) != 0; }
static void f1a3_tl_evict_all_cb(void *c pg_attribute_unused()) { (void) sift_rs_f1a3_cb(11, NULL, NULL, NULL, NULL, 0); }
static void f1a3_tl_unpin_cb(void *a) { (void) sift_rs_f1a3_cb(12, NULL, NULL, NULL, NULL, ((R3LogPin *) a)->relid); }
static void f1a3_dead_share_xact_cb(XactEvent e pg_attribute_unused(), void *a pg_attribute_unused()) { (void) sift_rs_f1a3_cb(13, NULL, NULL, NULL, NULL, 0); }
static void f1a3_flush_index(void *a) { if (sift_cwbuf_flush(a)) sift_col_maint_after_seal(a); }
static void f1a3_add_log_seg(SiftMetaPageData *m pg_attribute_unused(), SiftDirectoryData *d, Page e pg_attribute_unused(), void *a) { d->segs[d->nsegs++] = *(SiftSegEntry *) a; }
static void f1a3_dead_keys_cb(void *a) { (void) f1a3_cb_call(14, a, NULL, NULL, NULL, 0); }
static void f1a3_vfy_store(void *a) { (void) f1a3_cb_call(20, a, NULL, NULL, NULL, 0); }
static void f1a3_vfy_after(void *a) { (void) f1a3_cb_call(21, a, NULL, NULL, NULL, 0); }
static void f1a3_vfy_seg(void *a) { (void) f1a3_cb_call(22, a, NULL, NULL, NULL, 0); }
static void f1a3_vfy_tot(void *a) { (void) f1a3_cb_call(23, a, NULL, NULL, NULL, 0); }
static bool f1a3_vfy_extra(SiftCheck *ck, void *a) { return f1a3_cb_call(24, ck, a, NULL, NULL, 0) != 0; }
static void f1a3_vfy_heap(void *a) { (void) f1a3_cb_call(25, a, NULL, NULL, NULL, 0); }
static void f1a3_vfy_clean(void *a) { (void) f1a3_cb_call(26, a, NULL, NULL, NULL, 0); }
static void f1a3_vfy_part_bounds(void *a) { (void) f1a3_cb_call(27, a, NULL, NULL, NULL, 0); }
static void f1a3_vfy_dups(void *a) { (void) f1a3_cb_call(28, a, NULL, NULL, NULL, 0); }
static void f1a3_vfy_scope(void *a) { (void) f1a3_cb_call(29, a, NULL, NULL, NULL, 0); }
static bool f1a3_drop_dv(SiftTomb *s, uint32 n, void *a) { return f1a3_cb_call(16, ((DropCbCtx *) a)->rs_ctx, s, NULL, NULL, n) != 0; }
static void f1a3_vfy_heap_cb(Relation idx pg_attribute_unused(), ItemPointer tid, Datum *v, bool *isn, bool alive, void *st) { if (alive) (void) f1a3_cb_call(30, st, tid, v, isn, 0); }
static void f1a3_append_held(void *a) { sift_tomb_append_many(((TombFlushArg *) a)->index, sift_col_log_appender(((TombFlushArg *) a)->index), ((TombFlushArg *) a)->ents, ((TombFlushArg *) a)->n); }
static void
f1a3_vac_rebaseline(Relation idx, const void *a pg_attribute_unused(), int l pg_attribute_unused())
{
	Relation	h = table_open(idx->rd_index->indrelid, AccessShareLock);
	(void) sift_col_track_rebaseline(idx, h);
	table_close(h, NoLock);
}
static bool
f1a3_drop_keep(SiftTomb *t, void *arg)
{
	DropCbCtx  *d = arg;
	bool		removed = false;
	if (t->kind != SIFT_TOMB_DVEC && t->kind != SIFT_TOMB_DVEC_BODY && !SIFT_TOMB_IS_JOURNAL(t->kind) && d->cb != NULL)
	{
		ItemPointerData tid;
		sift_key_to_tid(t->key, &tid);
		removed = d->cb(&tid, d->state);
	}
	return sift_rs_f1a3_cb(15, d->rs_ctx, t, NULL, NULL, removed ? 1 : 0) != 0;
}
static const SiftCacheKind f1a3_leaf_kind = {"col_leaf_cache", f1a3_rc_oldest_cb, f1a3_rc_evict_one_cb, f1a3_rc_evict_all_cb};
static const SiftCacheKind f1a3_log_kind = {"col_tomblog", f1a3_tl_oldest_cb, f1a3_tl_evict_one_cb, f1a3_tl_evict_all_cb};
static const SiftF1VerifyOps f1a3_verify_ops = {
	.tracker_name = "col_verify", .cxt_name = "sift_col verify", .step_store = f1a3_vfy_store,
	.after_store = f1a3_vfy_after, .step_segment = f1a3_vfy_seg, .step_totals = f1a3_vfy_tot,
	.step_extra = f1a3_vfy_extra, .step_heap = f1a3_vfy_heap, .cleanup = f1a3_vfy_clean, .seg_test_gate = 18
};
SIFT_PG_LEAF(sift_root_pg_predicate, (int32 arg_i320, bool *arg_b0, uint32 arg_u320, uint32 arg_u321, void *arg_p0, void *arg_p1, void *arg_p2, int32 arg_i322, SiftErrBuf *err)) {
	int32 k = arg_i320;
	(*arg_b0) = k == 0 ? SearchSysCacheExists1(RELOID, ObjectIdGetDatum(arg_u320)) : k == 1 ? (get_rel_relkind(arg_u320) == RELKIND_RELATION && get_rel_namespace(arg_u320) == arg_u321) : k == 2 ? sift_col_list_has(arg_p0, arg_p1) : k == 3 ? sift_col_paths_redecide(arg_p0) : k == 4 ? sift_scope_stamp_key(arg_p0) : k == 5 ? sift_cschema_same_leaves(arg_p0, arg_p1, RelationGetDescr((Relation) arg_p2)) : k == 6 ? sift_col_def_shape_start(arg_p0, arg_i322) : k == 7 ? sift_col_def_has_kinds(arg_p0) : k == 8 ? list_member_oid(arg_p0, arg_u320) : k == 9 ? sift_cseg_keyed(arg_p1) : k == 10 ? sift_seg_is_wbuf(arg_p1) : sift_tbl_is_table(arg_p0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_relation, (void *arg_p0, uint32 *arg_u320, uint32 *arg_u321, uint32 *arg_u322, uint32 *arg_u323, uint32 *arg_u324, uint32 *arg_u325, int32 *arg_i321, int32 *arg_i322, int32 *arg_i323, void **arg_p1, void **arg_p3, void **arg_p4, void **arg_p5, void **arg_p6, bool *arg_b0, bool *arg_b1, bool *arg_b2, bool *arg_b3, bool *arg_b4, bool *arg_b5, uint64 *arg_u640, SiftErrBuf *err)) {
	Relation	rel = arg_p0;
	(*arg_u320) = RelationGetRelid(rel);
	(*arg_u321) = rel->rd_locator.relNumber;
	(*arg_u322) = RelationGetNamespace(rel);
	(*arg_u323) = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum((*arg_u320)));
	(*arg_u324) = rel->rd_index ? rel->rd_index->indrelid : InvalidOid;
	(*arg_u325) = (rel->rd_index && rel->rd_opcintype) ? rel->rd_opcintype[0] : InvalidOid;
	(*arg_i321) = rel->rd_rel->relkind;
	(*arg_i322) = rel->rd_index ? rel->rd_index->indnatts : RelationGetNumberOfAttributes(rel);
	(*arg_i323) = rel->rd_index ? IndexRelationGetNumberOfKeyAttributes(rel) : 0;
	(*arg_p1) = (void *) RelationGetRelationName(rel);
	(*arg_p3) = rel->rd_index ? rel->rd_index->indkey.values : NULL;
	(*arg_p4) = rel->rd_opfamily;
	(*arg_p5) = rel->rd_indcollation;
	(*arg_p6) = rel->rd_index ? (void *) RelationGetIndexPredicate(rel) : NULL;
	(*arg_b0) = rel->rd_index ? sift_index_known_out(rel) : false;
	(*arg_b1) = rel->rd_rel->relam == HEAP_TABLE_AM_OID;
	(*arg_b2) = rel->rd_index ? rel->rd_index->indisvalid : false;
	(*arg_b3) = rel->rd_index ? rel->rd_index->indisunique : false;
	(*arg_b4) = sift_col_is_index(rel);
	(*arg_b5) = rel->rd_index ? sift_index_ready(rel) : false;
	(*arg_u640) = rel->rd_rel->relam;
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_format, (int32 arg_i320, void **arg_p1, uint32 arg_u320, int32 *arg_i322, bool arg_b0, void *arg_p0, void *arg_p2, uint32 *arg_u321, uint32 arg_u322, void *arg_p3, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k <= 9)
		(*arg_p1) = k == 0 ? (void *) format_type_be(arg_u320) : k == 1 ? (void *) get_attname(arg_u320, (AttrNumber) (*arg_i322), arg_b0) : k == 2 ? (void *) sift_col_track_deaf(arg_p0) : k == 3 ? (void *) sift_col_open_heap_briefly(arg_p0, AccessShareLock, arg_p2) : k == 4 ? (void *) sift_col_peer_open(arg_u320) : k == 5 ? (void *) sift_col_index_ref(arg_p0) : k == 6 ? (void *) sift_col_leaf_name(arg_p0, arg_p2) : k == 7 ? (void *) RelationGetIndexList(arg_p0) : k == 8 ? list_nth(arg_p0, (*arg_i322)) : (void *) lcons_oid(arg_u320, get_partition_ancestors(arg_u320));
	else if (k <= 15)
		(k == 10 ? (void) ((*arg_i322) = get_attnum(arg_u320, arg_p0)) : k == 11 ? (void) ((*arg_i322) = list_length(arg_p0)) : k == 12 ? (void) ((*arg_i322) = (int32) sift_col_sketch_columns(arg_p0, (*arg_p1))) : k == 13 ? (void) ((*arg_u321) = get_opcode(get_opfamily_member(arg_u320, arg_u322, arg_u322, (StrategyNumber) (*arg_i322)))) : k == 14 ? (void) ((*arg_u321) = RelationGetNumberOfBlocks(arg_p0)) : (void) ((*arg_u321) = list_nth_oid(arg_p0, (*arg_i322))));
	else
		(k == 16 ? sift_col_set_option(arg_p0, arg_p2, arg_p3) : k == 17 ? sift_col_peer_close(arg_p0) : list_free(arg_p0));
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_catalog, (int32 arg_i320, bool arg_b0, uint32 arg_u320, bool arg_b3, bool *arg_b1, int32 *arg_i322, bool *arg_b2, double *arg_f640, SiftErrBuf *err)) {
	int32 k = arg_i320;
	HeapTuple	tp = arg_b0 ? SearchSysCache1(INDEXRELID, ObjectIdGetDatum(arg_u320)) : arg_b3 ? SearchSysCache2(ATTNUM, ObjectIdGetDatum(arg_u320), Int16GetDatum(k)) : SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(arg_u320), Int16GetDatum(k), BoolGetDatum(false));
	(*arg_b1) = HeapTupleIsValid(tp);
	(*arg_i322) = InvalidAttrNumber;
	if ((*arg_b1))
	{
		if (arg_b0)
		{
			Form_pg_index ix = (Form_pg_index) GETSTRUCT(tp);
			if (ix->indisvalid && ix->indisunique && ix->indimmediate && ix->indnkeyatts == 1 && ix->indnatts == 1 && ix->indkey.values[0] > 0 && heap_attisnull(tp, Anum_pg_index_indpred, NULL))
				(*arg_i322) = ix->indkey.values[0];
			(*arg_b2) = ix->indisprimary;
		}
		else if (arg_b3)
			(*arg_b2) = ((Form_pg_attribute) GETSTRUCT(tp))->attnotnull;
		else
			(*arg_f640) = ((Form_pg_statistic) GETSTRUCT(tp))->stadistinct;
		ReleaseSysCache(tp);
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_descriptor, (int32 arg_i320, void *arg_p0, bool *arg_b0, bool *arg_b1, int32 *arg_i322, uint32 *arg_u320, uint32 *arg_u321, int32 *arg_i323, bool *arg_b3, void **arg_p1, bool arg_b2, SiftErrBuf *err)) {
	int32 k = arg_i320;
	Relation	rel = arg_p0;
	TupleDesc	desc = RelationGetDescr(rel);
	(*arg_b0) = false;
	(*arg_b1) = true;
	(*arg_i322) = desc->natts;
	if (k > 0 && k <= desc->natts)
	{
		Form_pg_attribute a = TupleDescAttr(desc, k - 1);
		(*arg_u320) = a->atttypid;
		(*arg_u321) = a->attcollation;
		(*arg_i323) = a->attlen;
		(*arg_b3) = a->attbyval;
		(*arg_b0) = !a->attisdropped && a->attnotnull && sift_att_notnull_validated(RelationGetRelid(rel), (AttrNumber) k);
		(*arg_b1) = (a->atttypid == TEXTOID || a->atttypid == VARCHAROID) ? get_collation_isdeterministic(a->attcollation) : true;
		(*arg_p1) = arg_b2 ? (void *) pstrdup(NameStr(a->attname)) : (void *) NameStr(a->attname);
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_options, (int32 arg_i320, void *arg_p0, void **arg_p1, void **arg_p2, int32 *arg_i322, int32 *arg_i323, uint32 *arg_u320, uint32 *arg_u321, uint32 *arg_u322, uint32 *arg_u323, bool *arg_b0, bool *arg_b1, bool *arg_b2, bool *arg_b3, void **arg_p3, void **arg_p4, void **arg_p5, void **arg_p6, void **arg_p7, void **arg_p8, void **arg_p9, void **arg_p10, void **arg_p11, int32 *arg_i324, int32 *arg_i325, bool *arg_b4, bool *arg_b5, SiftErrBuf *err)) {
	int32 k = arg_i320;
	Relation	rel = arg_p0;
	if (k == 0)
	{
		const SiftColOptions *opt = sift_col_options(rel);
		(*arg_p1) = opt->ko_lead ? (void *) ((const char *) opt + opt->ko_lead) : NULL;
		(*arg_p2) = opt->ko_last ? (void *) ((const char *) opt + opt->ko_last) : NULL;
		(*arg_i322) = (int) opt->dict_lookup;
		(*arg_i323) = opt->ko_n;
		(*arg_u320) = (uint32) opt->superunit;
		(*arg_u321) = ((uint32) opt->ko_flags[0]) | ((uint32) opt->ko_flags[1] << 8) | ((uint32) opt->ko_flags[2] << 16) | ((uint32) opt->ko_flags[3] << 24);
		(*arg_u322) = sift_col_building;
		(*arg_u323) = GetTopTransactionIdIfAny();
		(*arg_b0) = opt->cube_minmax;
		(*arg_b1) = opt->cluster_advice;
		(*arg_b2) = opt->key_table;
		(*arg_b3) = opt->array_lengths == SIFT_COL_ARRLEN_ON;
	}
	else if (k == 1)
	{
		int32		w = (*arg_i322);
		(*arg_p1) = (void *) (w == 0 ? sift_col_options_row_key(rel) : w == 1 ? sift_col_options_point_tid_columns(rel) : w == 2 ? sift_col_options_key_order(rel) : w == 3 ? sift_col_options_hll_columns(rel) : w == 4 ? sift_col_options_count_columns(rel) : w == 5 ? sift_col_options_key_cut(rel) : w == 6 ? sift_col_options_preagg(rel) : w == 7 ? sift_col_options_rollup_leaves(rel) : w == 8 ? sift_col_options_rollup_columns(rel) : w == 9 ? sift_col_options_calendar_columns(rel) : w == 10 ? sift_col_options_key_columns(rel) : w == 11 ? sift_col_options_order_array_columns(rel) : w == 12 ? sift_col_options_order_layout(rel) : w == 13 ? sift_col_options_order_array_group(rel) : sift_col_options_sketches(rel));
	}
	else if (k == 2)
	{
		SiftColRel *cr = (*arg_b0) ? sift_col_rel_private(rel, (*arg_p1)) : ((*arg_p1) != NULL ? (SiftColRel *) (*arg_p1) : sift_col_rel(rel));	/* check-memory: allow no lock or catalog read before last use */
		(*arg_p2) = cr;
		(*arg_p3) = (void *) cr->schema;
		(*arg_p4) = cr->f1 ? &cr->f1->pagg : NULL;
		(*arg_p5) = cr->f1 ? cr->f1->cut : NULL;
		(*arg_p6) = cr->f1 ? &cr->f1->ncut : NULL;
		(*arg_p7) = cr->first;
		(*arg_p8) = cr->ret;
		(*arg_p9) = cr->scope_leaf;
		(*arg_p10) = cr->scope_cols;
		(*arg_p11) = cr->f1 ? (void *) cr->f1->policy : NULL;
		(*arg_u321) = cr->f1 ? (uint32) cr->f1->nconn : 0;
		(*arg_i322) = cr->rowkey_attno;
		(*arg_i323) = cr->nscope;
		(*arg_i324) = cr->natts;
		(*arg_i325) = cr->schema->ncols;
		(*arg_u320) = cr->f1 ? (uint32) cr->f1->ncut : 0;
		(*arg_b1) = cr->out;
		(*arg_b2) = cr->track;
		(*arg_b3) = cr->rowkey;
		(*arg_b4) = cr->stale;
		(*arg_b5) = sift_col_key_cut(cr);
	}
	else if (k == 4)
	{
		SiftColRel *cr = sift_col_rel(rel);	/* check-memory: allow no lock or catalog read before last use */
		(*arg_p1) = (void *) cr->meta.cols;
		(*arg_p2) = cr->first;
		(*arg_p3) = cr->nleaves;
		(*arg_p4) = cr->name;
		(*arg_p5) = cr->ret;
		(*arg_i322) = cr->natts;
		(*arg_i323) = cr->meta.ncols;
		(*arg_b0) = cr->track;
	}
	else
	{
		const SiftColIndexMeta *d = sift_col_index_defs(rel);
		(*arg_p1) = (void *) d;
		(*arg_i322) = d->ncols;
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_directory, (int32 arg_i320, void *arg_p0, bool arg_b0, bool arg_b1, uint32 *arg_u320, void **arg_p1, void **arg_p2, void **arg_p5, int32 *arg_i322, int32 *arg_i323, uint32 *arg_u321, uint32 *arg_u322, uint64 *arg_u640, uint64 *arg_u641, void **arg_p3, void **arg_p4, int32 *arg_i324, SiftErrBuf *err)) {
	int32 k = arg_i320;
	SiftDirSnapshot *snap = k == 0 ? sift_dir_read(arg_p0) : k == 1 ? sift_col_dir_read(arg_p0, arg_b0) : k == 3 ? (arg_b1 ? sift_dir_read_segs(arg_p0) : sift_col_dir_read_segs(arg_p0, arg_b0)) : k == 5 ? (SiftDirSnapshot *) arg_p0 : NULL;
	SiftDirSnapshot *sdir = NULL;
	if (k == 2)
		sift_col_dir_read_families(arg_p0, &snap, &sdir);
	else if (k == 4)
		(*arg_u320) = arg_b0 ? ((const SiftDirSnapshot *) arg_p0)->version : sift_dir_version(arg_p0);
	if (snap != NULL)
	{
		(*arg_p1) = snap;
		(*arg_p2) = snap->segs;
		(*arg_p5) = &snap->meta;
		(*arg_i322) = snap->nsegs;
		(*arg_i323) = snap->nchain;
		(*arg_u320) = snap->version;
		(*arg_u321) = snap->meta.flags;
		(*arg_u322) = snap->nchain > 0 ? snap->chain[0] : InvalidBlockNumber;
		(*arg_u640) = snap->meta.ndocs;
		(*arg_u641) = snap->meta.inserted;
	}
	if (sdir != NULL)
	{
		(*arg_p3) = sdir;
		(*arg_p4) = sdir->segs;
		(*arg_i324) = sdir->nsegs;
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_stats, (int32 arg_i320, int64 *arg_i640, void *arg_p0, bool *arg_b0, uint32 *arg_u320, uint32 *arg_u321, bool arg_b1, void **arg_p1, int32 *arg_i322, uint64 *arg_u640, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k == 0)
		(*arg_i640) = (int64) sift_store_free_stats(arg_p0).blocks;
	else if (k == 1)
		(*arg_b0) = sift_store_meta_peek(arg_p0, &(*arg_u320), &(*arg_u321));
	else if (k == 2)
		((*arg_b0) ? sift_store_verify(arg_p0) : arg_b1 ? sift_lane_alter_refuse(arg_p0, (*arg_p1)) : sift_store_rekey_layout(arg_p0, (*arg_u320)));
	else if (k == 3)
		(*arg_b0) = arg_b1 ? sift_segs_have_layout(arg_p0, (*arg_i322)) : sift_dir_layout_differs(arg_p0, (*arg_u320));
	else if (k == 4)
	{
		SiftSegEntry *segs;
		SiftDirChain ch;
		SiftDirPart *parts = NULL;
		(void) sift_dirchain_read(arg_p0, (*arg_u320), (*arg_u321), 0, &segs, &ch);
		(*arg_i322) = sift_dirchain_parts(&ch, &parts);
		(*arg_p1) = parts;
	}
	else if (k == 5)
	{
		SiftSegEntry seg = sift_tomb_new_segment(arg_p0, SIFT_SEG_TOMB, SIFT_COL_FORMAT_ROWKEY);
		sift_dir_update(arg_p0, &(SiftDirChange) {.fn = f1a3_add_log_seg, .arg = &seg, .nadd = 1, .extra = InvalidBuffer});
	}
	else
	{
		const SiftSegHeaderData *h = arg_p0;
		uint64		sum = 0;
		for (uint32 i = 0; i < h->nextents; i++)
			sum += h->extents[i].nblocks;
		(*arg_u640) = sum;
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_open, (int32 arg_i320, void **arg_p0, uint32 arg_u320, bool arg_b0, int32 arg_i322, bool arg_b1, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k <= 4)
		(*arg_p0) = k == 0 ? (void *) sift_col_open_inspect(arg_u320, NULL) : k == 1 ? (void *) relation_open(arg_b0 ? sift_rel_must_exist(arg_u320) : arg_u320, arg_i322) : k == 2 ? (void *) table_open(arg_u320, arg_i322) : k == 3 ? (void *) index_open(arg_u320, arg_i322) : (void *) try_relation_open(arg_u320, arg_i322);
	else if (k <= 7)
		(k == 5 ? relation_close : k == 6 ? index_close : table_close)((*arg_p0), arg_i322);
	else if (k == 8)
		(arg_b0 ? sift_inspect_require_ready((*arg_p0)) : arg_b1 ? sift_check_inspect(arg_u320) : sift_check_maintain(arg_u320));
	else
		(arg_b0 ? LockPage : UnlockPage)((*arg_p0), SIFT_MAINT_LOCK_BLKNO, ShareLock);
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_callbacks, (int32 arg_i320, void *arg_p0, uint64 arg_u640, uint32 arg_u320, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k <= 3)
	{
		if (k == 0 || k == 1)
			sift_syscache_register(RELOID, k == 0 ? f1a3_rc_inval_cb : f1a3_tl_inval_cb, (Datum) 0);
		if (k == 0 || k == 1)
			sift_cache_register(k == 0 ? &f1a3_leaf_kind : &f1a3_log_kind);
		if (k == 3)
			sift_xact_touch();
		if (k >= 1)
			sift_xact_callback(k == 1 ? f1a3_tl_xact_cb : k == 2 ? f1a3_batch_xact_cb : f1a3_dead_share_xact_cb, NULL);
		if (k == 2)
			sift_subxact_callback(f1a3_batch_subxact_cb, NULL);
	}
	else
	{
		MemoryContext cx = k == 4 ? ((EState *) arg_p0)->es_query_cxt : CurrentMemoryContext;
		R3LogPin   *p = MemoryContextAlloc(cx, sizeof(R3LogPin) + sizeof(uint64));
		*(uint64 *) (p + 1) = arg_u640;
		p->relid = arg_u320;
		p->cb = (MemoryContextCallback) {k == 4 ? f1a3_stmt_done_cb : f1a3_tl_unpin_cb, k == 4 ? (void *) (p + 1) : (void *) p, NULL};
		MemoryContextRegisterResetCallback(cx, &p->cb);
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_memory, (int32 arg_i320, void **arg_p2, bool arg_b1, void *arg_p0, void *arg_p1, bool arg_b0, uint64 arg_u640, int64 *arg_i640, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k <= 3)
		(*arg_p2) = k == 0 ? (arg_b1 ? (void *) sift_mem_allocset_create(arg_p0, arg_p1) : (void *) AllocSetContextCreateInternal(arg_p0 ? arg_p0 : CurrentMemoryContext, arg_p1, arg_b0 ? ALLOCSET_SMALL_MINSIZE : ALLOCSET_DEFAULT_MINSIZE, arg_b0 ? ALLOCSET_SMALL_INITSIZE : ALLOCSET_DEFAULT_INITSIZE, arg_b0 ? ALLOCSET_SMALL_MAXSIZE : ALLOCSET_DEFAULT_MAXSIZE)) : k == 1 ? (void *) sift_cache_create_context_in(CurrentMemoryContext, arg_p1) : k == 2 ? (void *) (arg_b0 ? CurrentMemoryContext : MemoryContextSwitchTo(arg_p0)) : arg_b0 ? (void *) pstrdup(arg_p0) : arg_b1 ? repalloc(arg_p0, (Size) arg_u640) : (pfree(arg_p0), NULL);
	else if (k == 4)
		(*arg_i640) = (int64) MemoryContextMemAllocated(arg_p0, arg_b0);
	else
		(arg_b0 ? MemoryContextDelete : MemoryContextReset)(arg_p0);
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_argument, (int32 arg_i320, void *arg_p0, bool *arg_b0, uint32 *arg_u320, bool arg_b1, int64 *arg_i640, bool arg_b2, double *arg_f640, bool arg_b3, bool *arg_b4, bool arg_b5, void **arg_p1, void *arg_p2, int32 arg_i322, void *arg_p3, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k == 0)
	{
		FunctionCallInfo fcinfo = arg_p0;
		if ((*arg_b0))
			(*arg_u320) = PG_GETARG_OID(0);
		if (arg_b1)
			(*arg_i640) = PG_GETARG_INT64(1);
		if (arg_b2)
			(*arg_f640) = PG_GETARG_FLOAT8(1);
		if (arg_b3)
			(*arg_b4) = PG_GETARG_BOOL(1);
		if (arg_b5)
		{
			InitMaterializedSRF(fcinfo, 0);
			(*arg_p1) = fcinfo->resultinfo;
		}
	}
	else if (k == 1)
	{
		ReturnSetInfo *rsi = arg_p0;
		const char *leaf = arg_p2;
		Datum		v[3] = {CStringGetTextDatum((const char *) (*arg_p1)), leaf ? CStringGetTextDatum(leaf) : (Datum) 0, Int64GetDatum((*arg_i640))};
		bool		nulls[3] = {false, leaf == NULL, false};
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	}
	else if (k == 2)
		sift_col_emit_clustering_row(arg_p0, (*arg_p1), arg_i322, arg_p2, (*arg_i640), arg_p3, (*arg_b0));
	else
		(*arg_b0) = arg_b1 ? (tuplestore_rescan(arg_p0), true) : tuplestore_gettupleslot(arg_p0, true, false, (*arg_p1));
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_limit, (int32 arg_i320, int64 *arg_i641, int64 arg_i640, void *arg_p0, bool arg_b0, int32 arg_i322, void *arg_p1, void *arg_p2, uint32 *arg_u320, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k == 0)
	{
		(*arg_i641) = arg_i640;
#ifdef SIFT_TESTING
		if (arg_p0 != NULL)
		{
#define X(id, macro, file, value, unit, what, behaviour, setting, hooked) if (strcmp((const char *) arg_p0, #id) == 0) (*arg_i641) = sift_limit_eff[SIFT_LIM_##id];
			SIFT_LIMITS(X)
#undef X
		}
#endif
	}
	else if (k == 1)
		sift_phase_visit(sift_resource_id(core_cache_eviction, leaf_evict_all_visits, count));
	else if (k == 2)
		ereport(arg_b0 ? ERROR : NOTICE, (arg_b0 ? errcode(arg_i322) : 0, errmsg("%s", (const char *) arg_p0), arg_p1 ? errdetail("%s", (const char *) arg_p1) : 0, arg_p2 ? errhint("%s", (const char *) arg_p2) : 0));
	else if (k == 3 && arg_b0)
		SIFT_CORRUPT((Relation) arg_p0, "%s", (const char *) arg_p1);
	else if (k == 3)
		sift_col_option_error(arg_p0, arg_p1, arg_p2);
	else
		(*arg_u320) = hash_bytes((const unsigned char *) arg_p0, (int) arg_i322);
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_column, (int32 arg_i320, void **arg_p1, int32 *arg_i322, void **arg_p0, void **arg_p2, int32 arg_i323, int32 arg_i324, void **arg_p4, void *arg_p3, uint32 *arg_u320, uint64 *arg_u640, uint64 *arg_u641, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k == 0 || k == 1)
	{
		SiftColRel *rel = (*arg_p1);
		if (k == 0)
		{
			rel->f1 = palloc0(sizeof(SiftColF1Rel));
			(*arg_i322) = sift_conn_leaves((*arg_p0), (*arg_p2), arg_i323, arg_i324, rel->f1->conn_found, &rel->f1->nconn);
		}
		else
		{
			rel->f1->policy = palloc(rel->schema->ncols * sizeof(SiftCcPolicy));
			sift_col_parse_compression((*arg_p0), (*arg_p2), rel->schema->ncols, rel->f1->policy);
		}
	}
	else if (k == 2)
		(*arg_p4) = (void *) sift_hll_spec_parse((*arg_p0), (*arg_p1), (*arg_p2), arg_p3);
	else if (k == 3)
	{
		const char *p = (*arg_p0);
		(*arg_p1) = sift_ident_take(&p, ",");
		(*arg_p0) = (void *) p;
	}
	else if (k == 4 || k == 5)
		(k == 4 ? (sift_col_alter_reconcile((*arg_p0)), sift_list_lookup_format1((*arg_p0))) : sift_conn_route_check_parents((*arg_p0), (*arg_p1), SIFT_FORMAT_MAJOR));
	else if (k == 6)
	{
		SiftColIndexMeta *m = palloc(sizeof(SiftColIndexMeta));
		*m = *sift_col_index_defs((*arg_p0));
		m->cols = sift_col_rel_private((*arg_p0), CurrentMemoryContext)->meta.cols;
		(*arg_p1) = m;
		(*arg_p2) = &m->stats;
		(*arg_u320) = m->heapoid;
	}
	else if (k == 7)
	{
		SiftColIndexStats *ms = (*arg_p2);
		BlockNumber rp = RelationGetNumberOfBlocks((*arg_p0));
		BlockNumber vis = 0;
		BlockNumber cln = 0;
		ms->heap_pages = rp;
		sift_vis_count((*arg_p0), rp, &vis, &cln);
		ms->allvisible_frac = rp > 0 ? (double) vis / rp : 0;
		ms->clean_frac = rp > 0 ? (double) cln / ((rp + SIFT_SB_PAGES - 1) / SIFT_SB_PAGES) : 0;
	}
	else
		sift_cwbuf_summary((*arg_p0), (*arg_p1), &(*arg_u640), &(*arg_u641));
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_command, (int32 arg_i320, uint32 *arg_u320, bool *arg_b0, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k < 5)
		(*arg_u320) = k == 0 ? GetCurrentCommandId(true) : k == 1 ? GetCurrentTransactionId() : k == 2 ? GetCurrentSubTransactionId() : k == 3 ? ReadNextTransactionId() : GetOldestNonRemovableTransactionId(NULL);
	else
		(*arg_b0) = TransactionIdIsCurrentTransactionId((*arg_u320));
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_write_buffer, (int32 arg_i320, bool *arg_b0, uint32 *arg_u320, void *arg_p0, int32 arg_i322, void *arg_p1, bool *arg_b1, void *arg_p2, void *arg_p3, void **arg_p4, void *arg_p5, bool *arg_b2, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k == 0)
		(*arg_b0) = sift_cwbuf_pending(&(*arg_u320));
	else if (k == 1)
		(*arg_b0) = sift_quarantine_run(arg_p0, SIFT_SKIP_WRITE, arg_i322 == 0 ? f1a3_flush_index : f1a3_dead_keys_cb, arg_p1);
	else if (k == 2)
		((*arg_b0) ? sift_quarantine_stopped(arg_p0, SIFT_SKIP_WRITE) : (*arg_b1) ? sift_col_maint_tick((*arg_u320), 0) : sift_conn_added_row(arg_p0, arg_p1, arg_p2, arg_p3));
	else if (k == 3)
	{
		SiftColRel *rel = arg_p0;
		SiftColRow	row;
		(*arg_p4) = sift_col_rel_rowcxt(rel);
		sift_col_make_row(rel, arg_p3, arg_p1, arg_p2, &row, (*arg_p4));
		if (!((*arg_b0) && sift_cwbuf_pend(arg_p5, &rel->f1->hint, rel->schema, &row, (*arg_u320), (*arg_b1), &(*arg_b2))))
			(*arg_b2) = sift_cwbuf_append(arg_p5, &rel->f1->hint, rel->schema, &row, (*arg_u320), (*arg_b1));
		MemoryContextReset((*arg_p4));
		if ((*arg_b2))
			sift_col_maint_after_seal(arg_p5);
		if (sift_cwbuf_arena_gc_wanted())
			sift_cwbuf_arena_gc();
	}
	else if (k == 4)
	{
		(*arg_b0) = sift_col_wbuf_ref;
		(*arg_b1) = sift_col_journal_validating;
		(*arg_b2) = arg_p0 ? sift_conn_journal_on(arg_p0) : false;
	}
	else
	{
		TombFlushArg f = {arg_p0, arg_p1, arg_i322};
		sift_quarantine_run(arg_p0, SIFT_SKIP_WRITE, f1a3_append_held, &f);
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_query, (int32 arg_i320, void *arg_p0, void **arg_p1, void **arg_p2, void **arg_p3, void **arg_p4, bool *arg_b0, bool *arg_b1, uint32 *arg_u320, int32 *arg_i322, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k == 0)
	{
		QueryDesc  *qd = arg_p0;
		PlannedStmt *ps = qd->plannedstmt;
		(*arg_p1) = qd->estate;
		(*arg_p2) = ps->planTree;
		(*arg_p3) = ps->subplans;
		(*arg_p4) = ps;
		(*arg_b0) = ps->commandType != CMD_SELECT || ps->hasModifyingCTE;
		(*arg_b1) = ps->commandType == CMD_DELETE || ps->hasModifyingCTE;
	}
	else if (k == 1)
	{
		ModifyTable *mt = (arg_p0 != NULL && IsA(arg_p0, ModifyTable)) ? (ModifyTable *) arg_p0 : NULL;
		(*arg_b0) = mt != NULL && mt->onConflictAction != ONCONFLICT_NONE;
		(*arg_b1) = mt != NULL && (mt->operation == CMD_UPDATE || mt->operation == CMD_MERGE || mt->onConflictAction == ONCONFLICT_UPDATE);
		(*arg_u320) = mt != NULL && mt->operation == CMD_INSERT && mt->onConflictAction == ONCONFLICT_UPDATE ? rt_fetch(mt->nominalRelation, ((PlannedStmt *) (*arg_p1))->rtable)->relid : InvalidOid;
	}
	else if (k == 2)
	{
		PlannedStmt *ps = arg_p0;
		int			n = sift_result_rel_count(ps);
		Oid		   *arr = n > 0 ? palloc(n * sizeof(Oid)) : NULL;
		int			i = 0;
		if (n > 0)
			sift_result_rel_collect(ps, arr, i);
		(*arg_p1) = arr;
		(*arg_i322) = n;
	}
	else if (k == 3)
	{
		(*arg_b0) = IsTransactionState() && ActivePortal != NULL;
		(*arg_b1) = (*arg_b0) && list_length(ActivePortal->stmts) == 1 && !(error_context_stack != NULL && error_context_stack->previous != NULL);
		(*arg_u320) = InvalidOid;
		if ((*arg_b1))
		{
			PlannedStmt *ps = linitial_node(PlannedStmt, ActivePortal->stmts);
			if (ps->utilityStmt != NULL && IsA(ps->utilityStmt, CopyStmt) && ((CopyStmt *) ps->utilityStmt)->is_from)
				(*arg_u320) = RangeVarGetRelid(((CopyStmt *) ps->utilityStmt)->relation, NoLock, true);
		}
	}
	else
	{
		Relation	tr = NULL;
		SysScanDesc sc = sift_host_oid_scan_begin(TriggerRelationId, TriggerRelidNameIndexId, Anum_pg_trigger_tgrelid, (*arg_u320), &tr);
		HeapTuple	tp;
		bool		found = false;
		while (!found && HeapTupleIsValid(tp = systable_getnext(sc)))
		{
			int16		t = ((Form_pg_trigger) GETSTRUCT(tp))->tgtype;
			found = TRIGGER_FOR_BEFORE(t) && !TRIGGER_FOR_ROW(t) && TRIGGER_FOR_INSERT(t);
		}
		systable_endscan(sc);
		table_close(tr, AccessShareLock);
		(*arg_b0) = found;
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_cache, (int32 arg_i320, void **arg_p0, void **arg_p1, void **arg_p2, uint64 *arg_u640, bool *arg_b0, uint32 *arg_u320, uint32 *arg_u321, uint32 *arg_u322, uint32 *arg_u323, uint32 *arg_u324, bool arg_b1, int32 arg_i322, int32 *arg_i323, int32 *arg_i324, int32 *arg_i325, bool *arg_b2, void **arg_p3, void *arg_p4, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k == 0)
	{
		MemoryContext cxt = sift_cache_create_context("sift cache tombstone log");
		SiftDirSnapshot **ds = MemoryContextAllocZero(cxt, sizeof(SiftDirSnapshot *));
		SiftTombLog *log = MemoryContextAllocZero(cxt, sizeof(SiftTombLog));
		sift_tomb_init(log, cxt, ds);
		log->spill = true;
		(*arg_p0) = cxt;
		(*arg_p1) = log;
		(*arg_p2) = ds;
	}
	else if (k == 1)
	{
		SiftTombLog *log = (*arg_p2);
		SiftMemTracker mt;
		sift_mem_init_sub(&mt, "col_tomb_log", (*arg_p1), false, sift_cache_limit_bytes() + SIFT_MEM_MIN_QUERY_BYTES);
		if (log->gen != 0 && log->gen != (*arg_u640))
			sift_tomb_forget(log);
		((*arg_b0) ? sift_tomb_sync : sift_tomb_sync_header)((*arg_p0), log);
		sift_mem_assert_within(&mt);
		sift_cache_commit();
	}
	else if (k == 2)
	{
		SiftTombLog *log = (*arg_p0);
		(*arg_b0) = log->keys_cover;
		(*arg_u640) = log->keys.lineage;
		(*arg_u320) = log->keys.trim;
		(*arg_u321) = log->keys.flags;
		(*arg_u322) = log->dvecs;
		(*arg_u323) = log->chan.base_xid;
		(*arg_u324) = log->chan.flags;
	}
	else if (k == 3)
	{
		SiftTombLog *log = (*arg_p1);
		if ((*arg_b0))
		{
			SiftTombKeys tk = log->keys;
			tk.trim = (*arg_u320);
			sift_tomb_set_keys((*arg_p0), log, &tk);
		}
		else
		{
			SiftTombChan ch = arg_b1 ? (SiftTombChan) {0} : log->chan;
			if (!arg_b1)
				ch.base_xid = FrozenTransactionId;
			sift_tomb_set_chan((*arg_p0), log, &ch);
		}
	}
	else if (k == 4)
	{
		IndexVacuumInfo *info = (*arg_p0);
		if (!sift_vacuum_owes(info, f1a3_vac_rebaseline, NULL))
			f1a3_vac_rebaseline(info->index, NULL, info->message_level);
		(*arg_p1) = info->index;
	}
	else if (k == 5)
	{
		(*arg_p1) = sift_scope_users((*arg_u320));
		(*arg_p2) = sift_conn_children((*arg_u320));
	}
	else if (k == 6)
	{
		Relation	u = (*arg_p0);
		SiftScopeSpecs *sp = sift_scope_specs(u);
		int			s = arg_i322;
		(*arg_b0) = sp != NULL;
		(*arg_i323) = sp ? sp->n : 0;
		(*arg_i324) = (sp && s >= 0 && s < sp->n) ? sift_scope_njournals(sp->s[s]) : 0;
		(*arg_i325) = u->rd_rel->relam == sift_catalog()->scope_am ? 0 : sift_col_is_index(u) ? (int32) sift_meta_resolve_major(u) : -1;
		if (arg_b1)
			(*arg_b2) = (*arg_i325) == 0 ? sift_scope_am_stamps(u, (*arg_p1), (*arg_i324)) : sift_scope_f2_stamps(u, s, (*arg_p1), (*arg_i324));
		else if ((*arg_b2))
			sift_scope_floor_get((*arg_p2), s, (*arg_p1));
	}
	else if (k == 7)
	{
		int32		m = arg_i322;
		if (m <= 2)
			(m == 0 ? sift_tomb_key_begin((*arg_p0), (*arg_p1), SIFT_TOMB_KEYS_KEY, CurrentMemoryContext) : m == 1 ? (void) ((*arg_p1) = (void *) sift_tomb_key_next((*arg_p0))) : sift_tomb_key_end((*arg_p0)));
		else if (m <= 5)
			(m == 3 ? sift_tomb_each_begin((*arg_p0), (*arg_p1), CurrentMemoryContext) : m == 4 ? (void) ((*arg_p1) = (void *) sift_tomb_each_next((*arg_p0), &(*arg_u320))) : sift_tomb_each_end((*arg_p0)));
		else if (m <= 8)
			(m == 6 ? sift_tomb_walk_begin((*arg_p0), (*arg_p1)) : m == 7 ? (void) ((*arg_p2) = sift_tomb_walk_next_rec((*arg_p0), (*arg_p1), &(*arg_u320))) : sift_tomb_walk_end((*arg_p0)));
		else if (m == 9)
		{
			DropCbCtx	d = {(IndexBulkDeleteCallback) (*arg_p2), (*arg_p3), arg_p4};
			(void) sift_tomb_rewrite_dv((*arg_p0), (*arg_p1), f1a3_drop_keep, f1a3_drop_dv, &d);
		}
		else
			sift_tomb_append_many((*arg_p0), (*arg_p1), (*arg_p2), (*arg_i323));
	}
	else
	{
		int32		m = arg_i322;
		if (m == 0)
		{
			uint64		cl = sift_col_dv_fold((*arg_p0), (*arg_p1), (*arg_u320));
			if ((*arg_p2) != NULL)
				((IndexBulkDeleteResult *) (*arg_p2))->tuples_removed += (double) cl;
		}
		else if (m <= 4)
			(*arg_p3) = m == 1 ? (void *) sift_col_dv_settle_begin((*arg_p0)) : m == 2 ? ((*arg_b0) = sift_col_dv_settled((*arg_p0), (*arg_p1), (*arg_u320)), NULL) : m == 3 ? (sift_col_dv_settle_end((*arg_p0)), NULL) : (void *) sift_col_dead_begin((*arg_p0), (*arg_p1), (*arg_p2));
		else if (m == 5)
			((*arg_b0) ? sift_col_dead_add((*arg_p0), (*arg_u640)) : arg_b1 ? sift_col_dead_note_row((*arg_p0), (*arg_p1), (AttrNumber) (*arg_i323)) : sift_col_dead_end((*arg_p0)));
		else
		{
			ItemPointerData tid;
			sift_key_to_tid((*arg_u640), &tid);
			(*arg_b0) = ((IndexBulkDeleteCallback) (*arg_p0))(&tid, (*arg_p1));
		}
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_owner, (int32 arg_i320, void *arg_p0, void **arg_p1, int64 *arg_i640, bool *arg_b0, bool arg_b1, uint64 arg_u640, void **arg_p2, void **arg_p3, void **arg_p4, int32 arg_i322, int64 arg_i641, SiftErrBuf *err)) {
	int32 k = arg_i320;
	ResourceOwner saved = CurrentResourceOwner;
	if (arg_p0 != NULL)
		CurrentResourceOwner = arg_p0;
	if (k == 0)
		(*arg_p1) = tuplesort_begin_datum(INT8OID, Int8LessOperator, InvalidOid, false, (int) (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 3) / 1024), NULL, TUPLESORT_NONE);
	else if (k == 1)
		tuplesort_putdatum((*arg_p1), Int64GetDatum((*arg_i640)), false);
	else if (k == 2)
		((*arg_b0) ? tuplesort_rescan : arg_b1 ? tuplesort_end : tuplesort_performsort)((*arg_p1));
	else if (k == 3)
	{
		Datum		d = 0;
		bool		isn = false;
		(*arg_b0) = tuplesort_getdatum((*arg_p1), true, false, &d, &isn, NULL);
		(*arg_i640) = DatumGetInt64(d);
	}
	else if (k == 4)
	{
		AttrNumber	att[] = {1, 2, 3};
		Oid			ops[] = {Int8LessOperator, Int4LessOperator, Int8LessOperator};
		Oid			coll[] = {InvalidOid, InvalidOid, InvalidOid};
		bool		nf[] = {false, false, false};
		Oid			tps[] = {INT8OID, INT4OID, INT8OID, BYTEAOID};
		TupleDesc	desc = CreateTemplateTupleDesc(4);
		bytea	   *img = palloc(VARHDRSZ + (Size) arg_u640);
		for (int i = 0; i < 4; i++)
			TupleDescInitEntry(desc, i + 1, "c", tps[i], -1, 0);
		sift_tupdesc_finalize(desc);
		SET_VARSIZE(img, VARHDRSZ + (Size) arg_u640);
		(*arg_p2) = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
		(*arg_p3) = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
		(*arg_p4) = img;
		(*arg_p1) = tuplesort_begin_heap(desc, 3, att, ops, coll, nf, (int) (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 3) / 1024), NULL, (*arg_b0) ? TUPLESORT_RANDOMACCESS : TUPLESORT_NONE);
	}
	else if (k == 5)
	{
		TupleTableSlot *put = (*arg_p2);
		memcpy(VARDATA((bytea *) (*arg_p3)), (*arg_p4), (Size) arg_u640);
		ExecClearTuple(put);
		put->tts_values[0] = Int64GetDatum((*arg_i640));
		put->tts_values[1] = Int32GetDatum(arg_i322);
		put->tts_values[2] = Int64GetDatum(arg_i641);
		put->tts_values[3] = PointerGetDatum((*arg_p3));
		memset(put->tts_isnull, false, 4);
		ExecStoreVirtualTuple(put);
		tuplesort_puttupleslot((*arg_p1), put);
	}
	else
	{
		bool		isn = false;
		(*arg_b0) = tuplesort_gettupleslot((*arg_p1), true, false, (*arg_p2), NULL);
		if ((*arg_b0))
			memcpy((*arg_p3), VARDATA_ANY(DatumGetByteaPP(slot_getattr((*arg_p2), 4, &isn))), (Size) arg_u640);
	}
	CurrentResourceOwner = saved;
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_verify, (int32 arg_i320, void **arg_p2, void *arg_p0, void **arg_p1, bool *arg_b0, void **arg_p3, void **arg_p4, void **arg_p5, void **arg_p6, int32 arg_i322, uint64 arg_u640, int64 arg_i640, int64 arg_i641, int64 arg_i642, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k == 0)
	{
		VfyShell	sh = {.rs_ctx = (*arg_p2), .owner = CurrentResourceOwner};
		sift_f1_verify_run(arg_p0, (*arg_p1), (*arg_b0), &f1a3_verify_ops, &sh, &sh.snap, &sh.seg, &sh.cxt, &sh.snapshot, &sh.errctx);
	}
	else if (k == 1)
	{
		VfyShell   *sh = arg_p0;
		(*arg_p1) = sh->rs_ctx;
		(*arg_p2) = sh->snap;
		(*arg_p3) = (void *) sh->seg;
		(*arg_p4) = sh->cxt;
		(*arg_p5) = sh->snapshot;
		(*arg_p6) = sh->owner;
	}
	else if (k == 2)
		(*arg_b0) = sift_check_step(arg_p0, SIFT_CHECK_WHOLE, arg_i322 == 0 ? f1a3_vfy_part_bounds : arg_i322 == 1 ? f1a3_vfy_dups : f1a3_vfy_scope, (*arg_p1));
	else if (k == 3)
	{
		IndexInfo  *info = BuildIndexInfo((*arg_p1));
		info->ii_Concurrent = true;
		table_index_build_scan(arg_p0, (*arg_p1), info, true, false, f1a3_vfy_heap_cb, (*arg_p3), table_beginscan_strat(arg_p0, (*arg_p2), 0, NULL, true, false));
	}
	else if (k == 4)
	{
		void	   *copy = memcpy(palloc((Size) arg_u640), (*arg_p2), (Size) arg_u640);
		sift_col_shape_values(arg_p0, PointerGetDatum(copy), (*arg_p1));
		pfree(copy);
	}
	else if (k == 5)
	{
		sift_w128	tot = sift_col_wide_join(arg_i640, arg_i641);
		int64		t;
		int32		d, m;
		sift_col_interval_raw(tot, arg_i642, &t, &d, &m);
		(*arg_b0) = sift_col_interval_total(t, d, m) == tot;
	}
	else if (k == 6)
	{
#ifdef SIFT_TESTING
		if (arg_p0 && sift_test_col_verify_inval)
		{
			sift_col_rel_poison(sift_col_rel(arg_p0));
			RelationCacheInvalidateEntry(RelationGetRelid((Relation) arg_p0));
		}
#endif
		sift_col_make_row((*arg_p1), (*arg_p2), (*arg_p3), (*arg_p4), (*arg_p5), (*arg_p6));
	}
	else
		((VfyShell *) arg_p0)->snap = (*arg_p1);
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_page, (int32 arg_i320, void **arg_p0, uint32 *arg_u320, uint32 *arg_u321, bool *arg_b0, bool arg_b4, int32 *arg_i322, uint64 *arg_u640, uint64 arg_u641, bool *arg_b1, bool arg_b2, void **arg_p1, bool arg_b3, void *arg_p2, void **arg_p3, void **arg_p4, int32 arg_i323, uint32 *arg_u322, uint32 *arg_u323, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k == 0)
	{
		Buffer		buf = ReadBuffer((*arg_p0), (*arg_u320));
		Page		pg;
		ItemId		lp;
		LockBuffer(buf, BUFFER_LOCK_SHARE);
		pg = BufferGetPage(buf);
		lp = PageGetItemId(pg, (OffsetNumber) (*arg_u321));
		(*arg_b0) = ItemIdIsNormal(lp) && HeapTupleHeaderIsSpeculative((HeapTupleHeader) PageGetItem(pg, lp));
		UnlockReleaseBuffer(buf);
	}
	else if (k == 1)
		(arg_b4 ? (void) ((*arg_i322) = DatumGetInt32(FunctionCall2Coll((*arg_p0), (*arg_u320), (Datum) (*arg_u640), (Datum) arg_u641))) : (void) ((*arg_b0) = (*arg_b1) ? DatumGetBool(FunctionCall2Coll((*arg_p0), (*arg_u320), (Datum) (*arg_u640), (Datum) arg_u641)) : arg_b2 ? index_fetch_heap((*arg_p0), (*arg_p1)) : arg_b3 ? index_getnext_slot((*arg_p0), ForwardScanDirection, (*arg_p1)) : sift_conn_record((*arg_p0), (*arg_u320), (Datum) (*arg_u640), (uint16) (*arg_u321), (*arg_p1))));
	else if (k == 2)
	{
		TypeCacheEntry *tc = lookup_type_cache((*arg_u320), TYPECACHE_EQ_OPR_FINFO);
		(*arg_p0) = &tc->eq_opr_finfo;
		(*arg_u321) = tc->eq_opr_finfo.fn_oid;
	}
	else if (k == 3)
	{
		if ((*arg_b0))
		{
			f1a3_probe_snap = *GetLatestSnapshot();
			f1a3_probe_snap.copied = false;
			f1a3_probe_snap.regd_count = 0;
			f1a3_probe_snap.active_count = 0;
			f1a3_probe_snap.curcid = (*arg_u320);
			(*arg_p1) = RegisterSnapshot(&f1a3_probe_snap);
		}
		else if ((*arg_b1))
			UnregisterSnapshot((*arg_p0));
		else
		{
			InitDirtySnapshot(f1a3_dirty_snap);
			(*arg_p1) = &f1a3_dirty_snap;
		}
	}
	else if (k == 4)
	{
		IndexScanDesc sc = sift_index_beginscan((*arg_p0), (*arg_p1), arg_p2 ? arg_p2 : SnapshotAny, (*arg_i322));
		(*arg_p3) = sc;
		(*arg_p4) = sc->xs_heapfetch;
	}
	else if (k == 5)
	{
		ScanKeyData sk;
		ScanKeyEntryInitialize(&sk, (*arg_i322), (AttrNumber) arg_i323, BTEqualStrategyNumber, (*arg_u320), (*arg_u321), (*arg_u322), (Datum) (*arg_u640));
		index_rescan((*arg_p0), &sk, 1, NULL, 0);
	}
	else if (k == 6)
	{
		ItemPointer t = index_getnext_tid((*arg_p0), ForwardScanDirection);
		(*arg_b0) = t != NULL;
		if (t != NULL)
		{
			(*arg_u320) = ItemPointerGetBlockNumber(t);
			(*arg_u321) = ItemPointerGetOffsetNumber(t);
		}
	}
	else if (k == 7)
		((*arg_b0) ? table_index_fetch_end((*arg_p0)) : (*arg_b1) ? ExecDropSingleTupleTableSlot((*arg_p0)) : index_endscan((*arg_p0)));
	else if (k == 8)
		(*arg_p1) = (*arg_b0) ? (void *) MakeSingleTupleTableSlot(RelationGetDescr((Relation) (*arg_p0)), &TTSOpsMinimalTuple) : (*arg_b1) ? (void *) table_slot_create((*arg_p0), NULL) : arg_b2 ? (void *) accumArrayResult((*arg_p0), (Datum) (*arg_u640), false, (*arg_u320), (*arg_p1)) : (void *) sift_table_index_fetch_begin((*arg_p0));
	else if (k == 9)
	{
		ItemPointerData tid;
		bool		again = (*arg_b1);
		bool		dead = false;
		ItemPointerSet(&tid, (*arg_u320), (OffsetNumber) (*arg_u321));
		(*arg_b0) = table_index_fetch_tuple((*arg_p0), &tid, (*arg_p1) ? (*arg_p1) : SnapshotAny, arg_p2, &again, arg_b2 ? NULL : &dead);
		(*arg_b1) = again;
		(*arg_u320) = ItemPointerGetBlockNumber(&tid);
		(*arg_u321) = ItemPointerGetOffsetNumber(&tid);
	}
	else if (k == 10)
		(*arg_u640) = (*arg_b1) ? (uint64) makeArrayResult((*arg_p0), (*arg_p1)) : (uint64) slot_getattr((*arg_p0), (AttrNumber) (*arg_i322), &(*arg_b0));
	else if (k == 11)
	{
		bool		ft = false;
		HeapTuple	tup = ExecFetchSlotHeapTuple((*arg_p0), false, &ft);
		HeapTupleHeader h = tup->t_data;
		(*arg_u320) = ItemPointerGetBlockNumber(&h->t_ctid);
		(*arg_u321) = ItemPointerGetOffsetNumber(&h->t_ctid);
		(*arg_u322) = !(h->t_infomask & HEAP_XMAX_INVALID) && !HEAP_XMAX_IS_LOCKED_ONLY(h->t_infomask) ? HeapTupleHeaderGetUpdateXid(h) : InvalidTransactionId;
		if (TransactionIdIsCurrentTransactionId((*arg_u322)))
			(*arg_u323) = HeapTupleHeaderGetCmax(h);
		(*arg_b0) = HeapTupleHeaderIsHotUpdated(h);
		if (ft)
			heap_freetuple(tup);
	}
	else
	{
		(*arg_b0) = false;
#ifdef SIFT_TESTING
		(*arg_b0) = (*arg_i322) == 0 ? sift_test_tombs_at_once : (*arg_i322) == 1 ? sift_test_no_supersede : (*arg_i322) == 2 ? sift_test_supersede_scan : sift_test_col_verify_inval;
#endif
	}
} SIFT_PG_END
