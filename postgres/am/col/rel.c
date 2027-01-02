#include "table/f1/ffi.h"
#include "access/relscan.h"
#include "catalog/indexing.h"
#include "catalog/partition.h"
#include "catalog/pg_constraint.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_statistic.h"
#include "catalog/pg_trigger.h"
#include "commands/tablecmds.h"
#include "common/hashfn.h"
#include "datatype/timestamp.h"
#include "nodes/parsenodes.h"
#include "parser/parsetree.h"
#include "storage/lwlock.h"
#include "storage/predicate.h"
#include "storage/procarray.h"
#include "tcop/pquery.h"
#include "utils/array.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "col/ffi.h"
#include "col/col.h"
#include "col/f1/ffi.h"
#include "col/f1/portable.h"
#include "col/f2/ffi.h"
#include "col/hll.h"
#include "core/cachebudget.h"
#include "core/ffi.h"
#include "core/f1/lane.h"
#include "core/maint/ffi.h"
#include "core/pg.h"
#include "core/sift.h"
#include "postgres/callbacks/am.h"
#ifdef SIFT_TESTING
extern Datum sift_rs_test_col_sections(PG_FUNCTION_ARGS);
PG_FUNCTION_INFO_V1(sift_test_col_sections);
PGDLLEXPORT Datum sift_test_col_sections(PG_FUNCTION_ARGS) { return sift_rs_test_col_sections(fcinfo); }
bool		sift_test_col_rel_inval = false;
bool		sift_test_col_net = true;
bool		sift_test_no_supersede = false;
bool		sift_test_tombs_at_once = false;
bool		sift_test_supersede_scan = false;
void sift_col_rel_poison(SiftColRel *r) {
	if (r->f1)
		memset(r->f1, 0x7f, sizeof(*r->f1));
	memset(r, 0x7f, sizeof(*r));
}
#endif
static SiftRing made_ring;
uint32_t sift_r3_f1_made_ring_slot(void) { return SIFT_RING_SLOT(made_ring, 8); }
typedef struct VfyShell {
	SiftErrCtx	errctx;
	Relation	index;
	Snapshot	snapshot;
	SiftDirSnapshot *snap;
	const SiftSegEntry *seg;
	MemoryContext cxt;
	ResourceOwner owner;
	void	   *rs_ctx;
} VfyShell;
typedef struct R3LogPin {
	MemoryContextCallback cb;
	Oid			relid;
} R3LogPin;
typedef struct TombFlushArg {
	Relation	index;
	const SiftTomb *ents;
	int			n;
} TombFlushArg;
typedef struct DropCbCtx {
	IndexBulkDeleteCallback cb;
	void	   *state;
	void	   *rs_ctx;
} DropCbCtx;
static SnapshotData f1a3_probe_snap;
static SnapshotData f1a3_dirty_snap;
extern uint64 sift_rs_f1a3_cb(uint32 id, void *a, void *b, void *c, void *d, uint64 u);
extern SiftStatus sift_rs_f1a3_cb_try(uint32 id, void *a, void *b, void *c, void *d, uint64 u, uint64 *out, SiftErrBuf *err);
void sift_col_make_row(SiftColRel *r, ItemPointer tid, const Datum *values, const bool *isnull, SiftColRow *row, MemoryContext mcxt)
{
	MemoryContext old = MemoryContextSwitchTo(mcxt);
	const SiftColSchema *sc = r->schema;
	int			ncols = sc->ncols;
	row->tid = *tid;
	row->ncols = ncols;
	row->val = palloc0_array(SiftColValue, ncols);
	row->elem = palloc0_array(SiftColValue *, ncols);
	for (int a = 1; a <= r->natts; a++) {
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
static uint64 f1a3_cb_call(uint32 id, void *a, void *b, void *c, void *d, uint64 u) {
	uint64		out = 0;
	VfyShell   *verify = id >= 20 && id <= 29 ? (id == 24 ? b : a) : NULL;
	SIFT_RS_CALL(verify ? verify->index : NULL, sift_rs_f1a3_cb_try(id, a, b, c, d, u, &out, &_sift_eb));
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
static void f1a3_vac_rebaseline(Relation idx, const void *a pg_attribute_unused(), int l pg_attribute_unused()) {
	Relation	h = table_open(idx->rd_index->indrelid, AccessShareLock);
	(void) sift_col_track_rebaseline(idx, h);
	table_close(h, NoLock);
}
static bool f1a3_drop_keep(SiftTomb *t, void *arg) {
	DropCbCtx  *d = arg;
	bool		removed = false;
	if (t->kind != SIFT_TOMB_DVEC && t->kind != SIFT_TOMB_DVEC_BODY && !SIFT_TOMB_IS_JOURNAL(t->kind) && d->cb != NULL) {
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
SIFT_PG_LEAF(sift_root_pg_relation,
			 (void *arg_p0, uint32 *arg_u320, uint32 *arg_u321, uint32 *arg_u322, uint32 *arg_u323,
			  uint32 *arg_u324, uint32 *arg_u325, int32 *arg_i321, int32 *arg_i322, int32 *arg_i323, void **arg_p1,
			  void **arg_p3, void **arg_p4, void **arg_p5, void **arg_p6, bool *arg_b0, bool *arg_b1, bool *arg_b2,
			  bool *arg_b3, bool *arg_b4, bool *arg_b5, uint64 *arg_u640, SiftErrBuf *err))
{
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
}
SIFT_PG_END SiftStatus sift_root_pg_format(int32 arg_i320, void **arg_p1, uint32 arg_u320, int32 *arg_i322, bool arg_b0, void *arg_p0, void *arg_p2, uint32 *arg_u321, uint32 arg_u322, void *arg_p3, SiftErrBuf *err) {
	int32 k = arg_i320;
	if (k == 8) {
		(*arg_p1) = list_nth(arg_p0, (*arg_i322));
		return SIFT_STATUS_OK;
	}
	if (k == 11) {
		(*arg_i322) = list_length(arg_p0);
		return SIFT_STATUS_OK;
	}
	if (k == 15) {
		(*arg_u321) = list_nth_oid(arg_p0, (*arg_i322));
		return SIFT_STATUS_OK;
	}
	if (k == 18 && arg_p0 == NULL)
		return SIFT_STATUS_OK;
	SIFT_LEAF_TRY(
		if (k <= 9)
			(*arg_p1) = k == 0	 ? (void *) format_type_be(arg_u320)
						: k == 1 ? (void *) get_attname(arg_u320, (AttrNumber) (*arg_i322), arg_b0)
						: k == 2 ? (void *) sift_col_track_deaf(arg_p0)
						: k == 3 ? (void *) sift_col_open_heap_briefly(arg_p0, AccessShareLock, arg_p2)
						: k == 4 ? (void *) sift_col_peer_open(arg_u320)
						: k == 5 ? (void *) sift_col_index_ref(arg_p0)
						: k == 6 ? (void *) sift_col_leaf_name(arg_p0, arg_p2)
						: k == 7 ? (void *) RelationGetIndexList(arg_p0)
								 : (void *) lcons_oid(arg_u320, get_partition_ancestors(arg_u320));
		else if (k <= 15)
			(k == 10   ? (void) ((*arg_i322) = get_attnum(arg_u320, arg_p0))
			 : k == 12 ? (void) ((*arg_i322) = (int32) sift_col_sketch_columns(arg_p0, (*arg_p1)))
			 : k == 13 ? (void) ((*arg_u321) = get_opcode(
									 get_opfamily_member(arg_u320, arg_u322, arg_u322, (StrategyNumber) (*arg_i322))))
					   : (void) ((*arg_u321) = RelationGetNumberOfBlocks(arg_p0)));
		else
			(k == 16 ? sift_col_set_option(arg_p0, arg_p2, arg_p3) : k == 17 ? sift_col_peer_close(arg_p0) : list_free(arg_p0));
	
	);
}
SIFT_PG_LEAF(sift_root_pg_catalog, (int32 arg_i320, bool arg_b0, uint32 arg_u320, bool arg_b3, bool *arg_b1, int32 *arg_i322, bool *arg_b2, double *arg_f640, SiftErrBuf *err)) {
	int32 k = arg_i320;
	HeapTuple tp = arg_b0	? SearchSysCache1(INDEXRELID, ObjectIdGetDatum(arg_u320))
				   : arg_b3 ? SearchSysCache2(ATTNUM, ObjectIdGetDatum(arg_u320), Int16GetDatum(k))
							: SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(arg_u320), Int16GetDatum(k),
											  BoolGetDatum(false));
	(*arg_b1) = HeapTupleIsValid(tp);
	(*arg_i322) = InvalidAttrNumber;
	if ((*arg_b1)) {
		if (arg_b0) {
			Form_pg_index ix = (Form_pg_index) GETSTRUCT(tp);
			if (ix->indisvalid && ix->indisunique && ix->indimmediate && ix->indnkeyatts == 1 && ix->indnatts == 1 && ix->indkey.values[0] > 0 && heap_attisnull(tp, Anum_pg_index_indpred, NULL))
				(*arg_i322) = ix->indkey.values[0];
			(*arg_b2) = ix->indisprimary;
		} else if (arg_b3)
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
	if (k > 0 && k <= desc->natts) {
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
SIFT_PG_LEAF(sift_root_pg_options,
			 (int32 arg_i320, void *arg_p0, void **arg_p1, void **arg_p2, int32 *arg_i322, int32 *arg_i323,
			  uint32 *arg_u320, uint32 *arg_u321, uint32 *arg_u322, uint32 *arg_u323, bool *arg_b0, bool *arg_b1,
			  bool *arg_b2, bool *arg_b3, void **arg_p3, void **arg_p4, void **arg_p5, void **arg_p6, void **arg_p7,
			  void **arg_p8, void **arg_p9, void **arg_p10, void **arg_p11, int32 *arg_i324, int32 *arg_i325,
			  bool *arg_b4, bool *arg_b5, SiftErrBuf *err))
{
	int32 k = arg_i320;
	Relation	rel = arg_p0;
	if (k == 0) {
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
	} else if (k == 1) {
		int32		w = (*arg_i322);
		(*arg_p1) = (void *) (w == 0	? sift_col_options_row_key(rel)
							  : w == 1	? sift_col_options_point_tid_columns(rel)
							  : w == 2	? sift_col_options_key_order(rel)
							  : w == 3	? sift_col_options_hll_columns(rel)
							  : w == 4	? sift_col_options_count_columns(rel)
							  : w == 5	? sift_col_options_key_cut(rel)
							  : w == 6	? sift_col_options_preagg(rel)
							  : w == 7	? sift_col_options_rollup_leaves(rel)
							  : w == 8	? sift_col_options_rollup_columns(rel)
							  : w == 9	? sift_col_options_calendar_columns(rel)
							  : w == 10 ? sift_col_options_key_columns(rel)
							  : w == 11 ? sift_col_options_order_array_columns(rel)
							  : w == 12 ? sift_col_options_order_layout(rel)
							  : w == 13 ? sift_col_options_order_array_group(rel)
										: sift_col_options_sketches(rel));
	} else if (k == 2) {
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
	} else if (k == 4) {
		SiftColRel *cr = sift_col_rel(rel);
		(*arg_p1) = (void *) cr->meta.cols;
		(*arg_p2) = cr->first;
		(*arg_p3) = cr->nleaves;
		(*arg_p4) = cr->name;
		(*arg_p5) = cr->ret;
		(*arg_i322) = cr->natts;
		(*arg_i323) = cr->meta.ncols;
		(*arg_b0) = cr->track;
	} else {
		const SiftColIndexMeta *d = sift_col_index_defs(rel);
		(*arg_p1) = (void *) d;
		(*arg_i322) = d->ncols;
	}
}
SIFT_PG_END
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
	else if (k == 4) {
		SiftSegEntry *segs;
		SiftDirChain ch;
		SiftDirPart *parts = NULL;
		(void) sift_dirchain_read(arg_p0, (*arg_u320), (*arg_u321), 0, &segs, &ch);
		(*arg_i322) = sift_dirchain_parts(&ch, &parts);
		(*arg_p1) = parts;
	} else if (k == 5) {
		SiftSegEntry seg = sift_tomb_new_segment(arg_p0, SIFT_SEG_TOMB, SIFT_COL_FORMAT_ROWKEY);
		sift_dir_update(arg_p0, &(SiftDirChange) {.fn = f1a3_add_log_seg, .arg = &seg, .nadd = 1, .extra = InvalidBuffer});
	} else {
		const SiftSegHeaderData *h = arg_p0;
		uint64		sum = 0;
		for (uint32 i = 0; i < h->nextents; i++)
			sum += h->extents[i].nblocks;
		(*arg_u640) = sum;
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_callbacks, (int32 arg_i320, void *arg_p0, uint64 arg_u640, uint32 arg_u320, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k <= 3) {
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
	} else {
		MemoryContext cx = k == 4 ? ((EState *) arg_p0)->es_query_cxt : CurrentMemoryContext;
		R3LogPin   *p = MemoryContextAlloc(cx, sizeof(R3LogPin) + sizeof(uint64));
		*(uint64 *) (p + 1) = arg_u640;
		p->relid = arg_u320;
		p->cb = (MemoryContextCallback) {k == 4 ? f1a3_stmt_done_cb : f1a3_tl_unpin_cb, k == 4 ? (void *) (p + 1) : (void *) p, NULL};
		MemoryContextRegisterResetCallback(cx, &p->cb);
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_argument,
			 (int32 arg_i320, void *arg_p0, bool *arg_b0, uint32 *arg_u320, bool arg_b1, int64 *arg_i640,
			  bool arg_b2, double *arg_f640, bool arg_b3, bool *arg_b4, bool arg_b5, void **arg_p1, void *arg_p2,
			  int32 arg_i322, void *arg_p3, SiftErrBuf *err))
{
	int32 k = arg_i320;
	if (k == 0) {
		FunctionCallInfo fcinfo = arg_p0;
		if ((*arg_b0))
			(*arg_u320) = PG_GETARG_OID(0);
		if (arg_b1)
			(*arg_i640) = PG_GETARG_INT64(1);
		if (arg_b2)
			(*arg_f640) = PG_GETARG_FLOAT8(1);
		if (arg_b3)
			(*arg_b4) = PG_GETARG_BOOL(1);
		if (arg_b5) {
			InitMaterializedSRF(fcinfo, 0);
			(*arg_p1) = fcinfo->resultinfo;
		}
	} else if (k == 1) {
		ReturnSetInfo *rsi = arg_p0;
		const char *leaf = arg_p2;
		Datum		v[3] = {CStringGetTextDatum((const char *) (*arg_p1)), leaf ? CStringGetTextDatum(leaf) : (Datum) 0, Int64GetDatum((*arg_i640))};
		bool		nulls[3] = {false, leaf == NULL, false};
		tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	} else if (k == 2)
		sift_col_emit_clustering_row(arg_p0, (*arg_p1), arg_i322, arg_p2, (*arg_i640), arg_p3, (*arg_b0));
	else
		(*arg_b0) = arg_b1 ? (tuplestore_rescan(arg_p0), true) : tuplestore_gettupleslot(arg_p0, true, false, (*arg_p1));
}
SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_limit, (int32 arg_i320, int64 *arg_i641, int64 arg_i640, void *arg_p0, bool arg_b0, int32 arg_i322, void *arg_p1, void *arg_p2, uint32 *arg_u320, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k == 0) {
		(*arg_i641) = arg_i640;
#ifdef SIFT_TESTING
		if (arg_p0 != NULL) {
#define X(id, macro, file, value, unit, what, behaviour, setting, hooked) if (strcmp((const char *) arg_p0, #id) == 0) (*arg_i641) = sift_limit_eff[SIFT_LIM_##id];
			SIFT_LIMITS(X)
#undef X
		}
#endif
	} else if (k == 1)
		sift_phase_visit(sift_resource_id(core_cache_eviction, leaf_evict_all_visits, count));
	else if (k == 2)
		ereport(arg_b0 ? ERROR : NOTICE, (arg_b0 ? errcode(arg_i322) : 0, errmsg("%s", (const char *) arg_p0),
										  arg_p1 ? errdetail("%s", (const char *) arg_p1) : 0,
										  arg_p2 ? errhint("%s", (const char *) arg_p2) : 0));
	else if (k == 3 && arg_b0)
		SIFT_CORRUPT((Relation) arg_p0, "%s", (const char *) arg_p1);
	else if (k == 3)
		sift_col_option_error(arg_p0, arg_p1, arg_p2);
	else
		(*arg_u320) = hash_bytes((const unsigned char *) arg_p0, (int) arg_i322);
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_write_buffer, (int32 arg_i320, bool *arg_b0, uint32 *arg_u320, void *arg_p0, int32 arg_i322, void *arg_p1, bool *arg_b1, void *arg_p2, void *arg_p3, void **arg_p4, void *arg_p5, bool *arg_b2, SiftErrBuf *err)) {
	int32 k = arg_i320;
	if (k == 0)
		(*arg_b0) = sift_cwbuf_pending(&(*arg_u320));
	else if (k == 1)
		(*arg_b0) = sift_quarantine_run(arg_p0, SIFT_SKIP_WRITE, arg_i322 == 0 ? f1a3_flush_index : f1a3_dead_keys_cb, arg_p1);
	else if (k == 2)
		((*arg_b0) ? sift_quarantine_stopped(arg_p0, SIFT_SKIP_WRITE) : (*arg_b1) ? sift_col_maint_tick((*arg_u320), 0) : sift_conn_added_row(arg_p0, arg_p1, arg_p2, arg_p3));
	else if (k == 3) {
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
	} else if (k == 4) {
		(*arg_b0) = sift_col_wbuf_ref;
		(*arg_b1) = sift_col_journal_validating;
		(*arg_b2) = arg_p0 ? sift_conn_journal_on(arg_p0) : false;
	} else {
		TombFlushArg f = {arg_p0, arg_p1, arg_i322};
		sift_quarantine_run(arg_p0, SIFT_SKIP_WRITE, f1a3_append_held, &f);
	}
} SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_cache,
			 (int32 arg_i320, void **arg_p0, void **arg_p1, void **arg_p2, uint64 *arg_u640, bool *arg_b0,
			  uint32 *arg_u320, uint32 *arg_u321, uint32 *arg_u322, uint32 *arg_u323, uint32 *arg_u324, bool arg_b1,
			  int32 arg_i322, int32 *arg_i323, int32 *arg_i324, int32 *arg_i325, bool *arg_b2, void **arg_p3,
			  void *arg_p4, SiftErrBuf *err))
{
	int32 k = arg_i320;
	if (k == 0) {
		MemoryContext cxt = sift_cache_create_context("sift cache tombstone log");
		SiftDirSnapshot **ds = MemoryContextAllocZero(cxt, sizeof(SiftDirSnapshot *));
		SiftTombLog *log = MemoryContextAllocZero(cxt, sizeof(SiftTombLog));
		sift_tomb_init(log, cxt, ds);
		log->spill = true;
		(*arg_p0) = cxt;
		(*arg_p1) = log;
		(*arg_p2) = ds;
	} else if (k == 1) {
		SiftTombLog *log = (*arg_p2);
		SiftMemTracker mt;
		sift_mem_init_sub(&mt, "col_tomb_log", (*arg_p1), false, sift_cache_limit_bytes() + SIFT_MEM_MIN_QUERY_BYTES);
		if (log->gen != 0 && log->gen != (*arg_u640))
			sift_tomb_forget(log);
		((*arg_b0) ? sift_tomb_sync : sift_tomb_sync_header)((*arg_p0), log);
		sift_mem_assert_within(&mt);
		sift_cache_commit();
	} else if (k == 2) {
		SiftTombLog *log = (*arg_p0);
		(*arg_b0) = log->keys_cover;
		(*arg_u640) = log->keys.lineage;
		(*arg_u320) = log->keys.trim;
		(*arg_u321) = log->keys.flags;
		(*arg_u322) = log->dvecs;
		(*arg_u323) = log->chan.base_xid;
		(*arg_u324) = log->chan.flags;
	} else if (k == 3) {
		SiftTombLog *log = (*arg_p1);
		if ((*arg_b0)) {
			SiftTombKeys tk = log->keys;
			tk.trim = (*arg_u320);
			sift_tomb_set_keys((*arg_p0), log, &tk);
		} else {
			SiftTombChan ch = arg_b1 ? (SiftTombChan) {0} : log->chan;
			if (!arg_b1)
				ch.base_xid = FrozenTransactionId;
			sift_tomb_set_chan((*arg_p0), log, &ch);
		}
	} else if (k == 4) {
		IndexVacuumInfo *info = (*arg_p0);
		if (!sift_vacuum_owes(info, f1a3_vac_rebaseline, NULL))
			f1a3_vac_rebaseline(info->index, NULL, info->message_level);
		(*arg_p1) = info->index;
	} else if (k == 5) {
		(*arg_p1) = sift_scope_users((*arg_u320));
		(*arg_p2) = sift_conn_children((*arg_u320));
	} else if (k == 6) {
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
	} else if (k == 7) {
		if ((*arg_b0)) {
			DropCbCtx	d = {(IndexBulkDeleteCallback) (*arg_p2), (*arg_p3), arg_p4};
			(void) sift_tomb_rewrite_dv((*arg_p0), (*arg_p1), f1a3_drop_keep, f1a3_drop_dv, &d);
		} else
			sift_tomb_append_many((*arg_p0), (*arg_p1), (*arg_p2), (*arg_i323));
	} else {
		int32		m = arg_i322;
		if (m == 0) {
			uint64		cl = sift_col_dv_fold((*arg_p0), (*arg_p1), (*arg_u320));
			if ((*arg_p2) != NULL)
				((IndexBulkDeleteResult *) (*arg_p2))->tuples_removed += (double) cl;
		} else if (m <= 4)
			(*arg_p3) = m == 1	 ? (void *) sift_col_dv_settle_begin((*arg_p0))
						: m == 2 ? ((*arg_b0) = sift_col_dv_settled((*arg_p0), (*arg_p1), (*arg_u320)), NULL)
						: m == 3 ? (sift_col_dv_settle_end((*arg_p0)), NULL)
								 : (void *) sift_col_dead_begin((*arg_p0), (*arg_p1), (*arg_p2));
		else if (m == 5)
			((*arg_b0) ? sift_col_dead_add((*arg_p0), (*arg_u640)) : arg_b1 ? sift_col_dead_note_row((*arg_p0), (*arg_p1), (AttrNumber) (*arg_i323)) : sift_col_dead_end((*arg_p0)));
		else {
			ItemPointerData tid;
			sift_key_to_tid((*arg_u640), &tid);
			(*arg_b0) = ((IndexBulkDeleteCallback) (*arg_p0))(&tid, (*arg_p1));
		}
	}
}
SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_verify,
			 (int32 arg_i320, void **arg_p2, void *arg_p0, void **arg_p1, bool *arg_b0, void **arg_p3,
			  void **arg_p4, void **arg_p5, void **arg_p6, int32 arg_i322, uint64 arg_u640, int64 arg_i640,
			  int64 arg_i641, int64 arg_i642, SiftErrBuf *err))
{
	int32 k = arg_i320;
	if (k == 0) {
		VfyShell	sh = {.index = (*arg_p1), .rs_ctx = (*arg_p2), .owner = CurrentResourceOwner};
		sift_f1_verify_run(arg_p0, (*arg_p1), (*arg_b0), &f1a3_verify_ops, &sh, &sh.snap, &sh.seg, &sh.cxt, &sh.snapshot, &sh.errctx);
	} else if (k == 1) {
		VfyShell   *sh = arg_p0;
		(*arg_p1) = sh->rs_ctx;
		(*arg_p2) = sh->snap;
		(*arg_p3) = (void *) sh->seg;
		(*arg_p4) = sh->cxt;
		(*arg_p5) = sh->snapshot;
		(*arg_p6) = sh->owner;
	} else if (k == 2)
		(*arg_b0) = sift_check_step(arg_p0, SIFT_CHECK_WHOLE, arg_i322 == 0 ? f1a3_vfy_part_bounds : arg_i322 == 1 ? f1a3_vfy_dups : f1a3_vfy_scope, (*arg_p1));
	else if (k == 3) {
		IndexInfo  *info = BuildIndexInfo((*arg_p1));
		info->ii_Concurrent = true;
		table_index_build_scan(arg_p0, (*arg_p1), info, true, false, f1a3_vfy_heap_cb, (*arg_p3), table_beginscan_strat(arg_p0, (*arg_p2), 0, NULL, true, false));
	} else if (k == 4) {
		void	   *copy = palloc(Max((Size) arg_u640, 1));
		if (arg_u640 > 0)
			memcpy(copy, (*arg_p2), (Size) arg_u640);
		sift_col_shape_values(arg_p0, PointerGetDatum(copy), (*arg_p1));
		pfree(copy);
	} else if (k == 5) {
		sift_w128	tot = sift_col_wide_join(arg_i640, arg_i641);
		int64		t;
		int32		d, m;
		sift_col_interval_raw(tot, arg_i642, &t, &d, &m);
		(*arg_b0) = sift_col_interval_total(t, d, m) == tot;
	} else if (k == 6) {
#ifdef SIFT_TESTING
		if (arg_p0 && sift_test_col_verify_inval) {
			sift_col_rel_poison(sift_col_rel(arg_p0));
			RelationCacheInvalidateEntry(RelationGetRelid((Relation) arg_p0));
		}
#endif
		sift_col_make_row((*arg_p1), (*arg_p2), (*arg_p3), (*arg_p4), (*arg_p5), (*arg_p6));
	} else
		((VfyShell *) arg_p0)->snap = (*arg_p1);
}
SIFT_PG_END
SIFT_PG_LEAF(sift_root_pg_page,
			 (int32 arg_i320, void **arg_p0, uint32 *arg_u320, uint32 *arg_u321, bool *arg_b0, bool arg_b4,
			  int32 *arg_i322, uint64 *arg_u640, uint64 arg_u641, bool *arg_b1, bool arg_b2, void **arg_p1,
			  bool arg_b3, void *arg_p2, void **arg_p3, void **arg_p4, int32 arg_i323, uint32 *arg_u322,
			  uint32 *arg_u323, SiftErrBuf *err))
{
	int32 k = arg_i320;
	if (k == 0) {
		Buffer		buf = ReadBuffer((*arg_p0), (*arg_u320));
		Page		pg;
		ItemId		lp;
		LockBuffer(buf, BUFFER_LOCK_SHARE);
		pg = BufferGetPage(buf);
		lp = PageGetItemId(pg, (OffsetNumber) (*arg_u321));
		(*arg_b0) = ItemIdIsNormal(lp) && HeapTupleHeaderIsSpeculative((HeapTupleHeader) PageGetItem(pg, lp));
		UnlockReleaseBuffer(buf);
	} else if (k == 1)
		(arg_b4
			 ? (void) ((*arg_i322) = DatumGetInt32(
						   FunctionCall2Coll((*arg_p0), (*arg_u320), (Datum) (*arg_u640), (Datum) arg_u641)))
			 : (void) ((*arg_b0) = (*arg_b1) ? DatumGetBool(FunctionCall2Coll(
												   (*arg_p0), (*arg_u320), (Datum) (*arg_u640), (Datum) arg_u641))
								   : arg_b2	 ? index_fetch_heap((*arg_p0), (*arg_p1))
								   : arg_b3	 ? index_getnext_slot((*arg_p0), ForwardScanDirection, (*arg_p1))
											 : sift_conn_record((*arg_p0), (*arg_u320), (Datum) (*arg_u640),
																(uint16) (*arg_u321), (*arg_p1))));
	else if (k == 2) {
		TypeCacheEntry *tc = lookup_type_cache((*arg_u320), TYPECACHE_EQ_OPR_FINFO);
		(*arg_p0) = &tc->eq_opr_finfo;
		(*arg_u321) = tc->eq_opr_finfo.fn_oid;
	} else if (k == 3) {
		if ((*arg_b0)) {
			f1a3_probe_snap = *GetLatestSnapshot();
			f1a3_probe_snap.copied = false;
			f1a3_probe_snap.regd_count = 0;
			f1a3_probe_snap.active_count = 0;
			f1a3_probe_snap.curcid = (*arg_u320);
			(*arg_p1) = RegisterSnapshot(&f1a3_probe_snap);
		} else if ((*arg_b1))
			UnregisterSnapshot((*arg_p0));
		else {
			InitDirtySnapshot(f1a3_dirty_snap);
			(*arg_p1) = &f1a3_dirty_snap;
		}
	} else if (k == 4) {
		IndexScanDesc sc = sift_index_beginscan((*arg_p0), (*arg_p1), arg_p2 ? arg_p2 : SnapshotAny, (*arg_i322));
		(*arg_p3) = sc;
		(*arg_p4) = sc->xs_heapfetch;
	} else if (k == 5) {
		ScanKeyData sk;
		ScanKeyEntryInitialize(&sk, (*arg_i322), (AttrNumber) arg_i323, BTEqualStrategyNumber, (*arg_u320), (*arg_u321), (*arg_u322), (Datum) (*arg_u640));
		index_rescan((*arg_p0), &sk, 1, NULL, 0);
	} else if (k == 6) {
		ItemPointer t = index_getnext_tid((*arg_p0), ForwardScanDirection);
		(*arg_b0) = t != NULL;
		if (t != NULL) {
			(*arg_u320) = ItemPointerGetBlockNumber(t);
			(*arg_u321) = ItemPointerGetOffsetNumber(t);
		}
	} else if (k == 7)
		((*arg_b0) ? table_index_fetch_end((*arg_p0)) : (*arg_b1) ? ExecDropSingleTupleTableSlot((*arg_p0)) : index_endscan((*arg_p0)));
	else if (k == 8)
		(*arg_p1) =
			(*arg_b0)
				? (void *) MakeSingleTupleTableSlot(RelationGetDescr((Relation) (*arg_p0)), &TTSOpsMinimalTuple)
			: (*arg_b1) ? (void *) table_slot_create((*arg_p0), NULL)
			: arg_b2	? (void *) accumArrayResult((*arg_p0), (Datum) (*arg_u640), false, (*arg_u320), (*arg_p1))
						: (void *) sift_table_index_fetch_begin((*arg_p0));
	else if (k == 9) {
		ItemPointerData tid;
		bool		again = (*arg_b1);
		bool		dead = false;
		ItemPointerSet(&tid, (*arg_u320), (OffsetNumber) (*arg_u321));
		(*arg_b0) = table_index_fetch_tuple((*arg_p0), &tid, (*arg_p1) ? (*arg_p1) : SnapshotAny, arg_p2, &again, arg_b2 ? NULL : &dead);
		(*arg_b1) = again;
		(*arg_u320) = ItemPointerGetBlockNumber(&tid);
		(*arg_u321) = ItemPointerGetOffsetNumber(&tid);
	} else if (k == 10)
		(*arg_u640) = (*arg_b1) ? (uint64) makeArrayResult((*arg_p0), (*arg_p1)) : (uint64) slot_getattr((*arg_p0), (AttrNumber) (*arg_i322), &(*arg_b0));
	else if (k == 11) {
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
	} else {
		(*arg_b0) = false;
#ifdef SIFT_TESTING
		(*arg_b0) = (*arg_i322) == 0 ? sift_test_tombs_at_once : (*arg_i322) == 1 ? sift_test_no_supersede : (*arg_i322) == 2 ? sift_test_supersede_scan : sift_test_col_verify_inval;
#endif
	}
}
SIFT_PG_END
SiftStatus sift_r3_ixscan_fetch_heap(void *p0, bool *found_out, SiftErrBuf *err) {
	*found_out = false;
	CF_TRY(err, SiftIxScan *s = p0; *found_out = false;
		while (!*found_out && ((*found_out = index_fetch_heap(s->scan, s->slot)) || s->scan->xs_heap_continue)));
}
SiftStatus sift_r3_ixscan_open_and_rescan(void *p0, void *keys, SiftErrBuf *err) {
	CF_TRY(err, SiftIxScan *s = p0;
		if (!s->scan) (s->scan = sift_index_beginscan(s->rel, s->ix, s->snap, s->nkeys)),
			(s->scan->xs_want_itup = s->ios), (s->slot = table_slot_create(s->rel, NULL)),
			(s->islot = s->ios ? MakeSingleTupleTableSlot(RelationGetDescr(s->rel), &TTSOpsVirtual) : NULL);
		index_rescan(s->scan, keys, s->nkeys, NULL, 0));
}
SiftStatus sift_r3_ixscan_index_row(void *p0, uint32 blk, void **slot_out, SiftErrBuf *err) {
	*slot_out = NULL;
	CF_TRY(err, SiftIxScan *s = p0; TupleTableSlot *slot = s->islot;
		PredicateLockPage(s->rel, (BlockNumber) blk, s->snap), ExecClearTuple(slot),
		memset(slot->tts_isnull, true, slot->tts_tupleDescriptor->natts * sizeof(bool));
		for (int i = 0; i < s->natts; i++) slot->tts_values[s->att[i] - 1] =
			index_getattr(s->scan->xs_itup, s->pos[i], s->scan->xs_itupdesc, &slot->tts_isnull[s->att[i] - 1]);
		*slot_out = ExecStoreVirtualTuple(slot));
}
SiftStatus sift_cm_proj_quote_ident(bool b0, uint64 source, const void *p0, void **result_out, SiftErrBuf *eb) {
	CF_TRY(eb, (*result_out = (void *) (b0 ? quote_qualified_identifier(sift_namespace_name(get_rel_namespace(sift_rel_must_exist((Oid) source))), sift_rel_name((Oid) source)) : quote_identifier(p0))));
}
SiftStatus sift_cm_alter_base(void *p0, void *heap, SiftErrBuf *eb) {
	CF_TRY(eb, SiftListLookupSource lk = sift_list_lookup_source(p0); sift_derived_check_base_alter(heap, p0), sift_list_lookup_ddl(&lk));
}
SiftStatus sift_cm_auto_parents(uint64 u0, const void *stmt, void **out_p1, int64 *out_i1, SiftErrBuf *eb) {
	CF_TRY(eb, Oid child = (Oid) u0; int cap = 16, n = 0; uint64 *arr = NULL; Bitmapset *cols = NULL;
	foreach_node(IndexElem, elem, ((const IndexStmt *) stmt)->indexParams) {
		AttrNumber a = elem->name ? get_attnum(child, elem->name) : InvalidAttrNumber;
		if (a > 0 && sift_conn_integer_type(get_atttype(child, a))) cols = bms_add_member(cols, a);
	}
	if (cols) {
		Relation cat;
		SysScanDesc scan = sift_host_oid_scan_begin(ConstraintRelationId, ConstraintRelidTypidNameIndexId, Anum_pg_constraint_conrelid, child, &cat);
		HeapTuple tup;
		while (HeapTupleIsValid(tup = systable_getnext(scan))) {
			Form_pg_constraint fk = (Form_pg_constraint) GETSTRUCT(tup);
			int nf; AttrNumber from[INDEX_MAX_KEYS], to[INDEX_MAX_KEYS];
			if (fk->contype == CONSTRAINT_FOREIGN && fk->convalidated && fk->confrelid != child) {
				DeconstructFkConstraintRow(tup, &nf, from, to, NULL, NULL, NULL, NULL, NULL);
				if (nf == 1 && bms_is_member(from[0], cols) && sift_conn_integer_type(get_atttype(fk->confrelid, to[0])))
					(arr = !arr ? palloc_array(uint64, cap) : n >= cap ? repalloc_array(arr, uint64, (cap *= 2)) : arr),
					(arr[n++] = ((uint64) fk->confrelid << 16) | (uint16) to[0]);
			}
		}
		systable_endscan(scan), table_close(cat, AccessShareLock), bms_free(cols);
	}
	(*out_p1 = arr), (*out_i1 = n));
}
SiftStatus sift_r3_lock_build_option_try(void *stmt, const char *name, void **out, SiftErrBuf *err) {
	CF_TRY(err, const char *val = "";
		foreach_node(DefElem, opt, ((const IndexStmt *) stmt)->options)
			if (!opt->defnamespace && strcmp(opt->defname, name) == 0 && opt->arg) val = defGetString(opt);
		*out = (void *) val);
}
SiftStatus sift_r3_pred_date_midnight_try(Oid type, DateADT day, int64 *ts, SiftErrBuf *eb) {
	CF_TRY(eb, int overflow = 0; *ts = type == TIMESTAMPOID ? sift_date_to_ts(day, &overflow) : sift_date_to_tz(day, &overflow));
}
SiftStatus sift_r3_pred_ts_to_tz_try(Datum value, int64 *tz, int *overflow, SiftErrBuf *eb) {
	CF_TRY(eb, *overflow = 0; *tz = sift_ts_to_tz((Timestamp) value, overflow));
}
SiftStatus sift_r3_opt_expand_key_order_try(void **op, void *p1, int i1, bool autochosen, SiftErrBuf *err) {
	CF_TRY(err, SiftColOptions *o = *op; const SiftKeyOrderItem *items = p1; int n = (int) i1; size_t base = VARSIZE(o), need = 0;
	for (int i = 0; i < n; i++) need += strlen(items[i].name) + 1;
	o = repalloc(o, base + need + 1);
	char *dst = (char *) o + base; size_t rem = need + 1; o->ko_n = n;
	for (int i = 0; i < n; i++) {
		int wrote = snprintf(dst, rem, "%s", items[i].name);
		size_t step = (wrote >= 0 && (size_t) wrote < rem) ? (size_t) wrote + 1 : rem;
		o->ko_name[i] = dst - (char *) o; o->ko_flags[i] = items[i].flags; dst += step; rem -= step; pfree(items[i].name);
	}
	sift_rs_col_expand_ko_offsets(o->ko_name, n, autochosen, &o->ko_lead, &o->ko_last, &o->ko_group, &o->ko_key),
	(o->ko_auto = autochosen), SET_VARSIZE(o, dst - (char *) o), (*op = o));
}
SiftStatus sift_cm_file_view(void *idx, const void *p1, void **result_out, SiftErrBuf *eb) {
	CF_TRY(eb, Relation v = idx; Size osz = v->rd_options ? VARSIZE(v->rd_options) : 0;
		Relation nv = memcpy(palloc(MAXALIGN(sizeof(RelationData)) + osz), v, sizeof(RelationData));
		(nv->rd_options = osz > 0 ? memcpy((char *) nv + MAXALIGN(sizeof(RelationData)), v->rd_options, osz) : NULL),
		(nv->rd_locator = *(const RelFileLocator *) p1), (nv->rd_refcnt = 0), (nv->rd_smgr = NULL),
		sift_pg_set_relation_cache(nv, NULL), (nv->pgstat_enabled = false), (nv->pgstat_info = NULL),
		(nv->rd_indexcxt = AllocSetContextCreate(CurrentMemoryContext, "sift_col replaced file", ALLOCSET_SMALL_SIZES)),
		(*result_out = nv));
}
SiftStatus sift_cm_free_view(void *p0, SiftErrBuf *eb) {
	CF_TRY(eb, Relation v = p0; RelationCloseSmgr(v), sift_cache_delete_context(v->rd_indexcxt), pfree(v));
}
SiftStatus sift_r3_lock_db_has_extension_try(bool *out, SiftErrBuf *err) { CF_TRY(err, (*out = sift_db_has_extension())); }
SiftStatus sift_cm_lock_conflicts(uint64 relid, int64 ROW_EXCLUSIVE_LOCK, void **out_p0, int64 *out_i2, SiftErrBuf *eb) {
	CF_TRY(eb, LOCKTAG tag; int count = 0; SET_LOCKTAG_RELATION(tag, MyDatabaseId, (Oid) relid);
		(*out_p0 = GetLockConflicts(&tag, (LOCKMODE) ROW_EXCLUSIVE_LOCK, &count)), (*out_i2 = count));
}
SiftStatus sift_cm_not_null(uint64 u0, int64 key, bool *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = sift_att_notnull_validated((Oid) u0, (AttrNumber) key))); }
SiftStatus sift_cm_foreign_key(void *heap, int64 attno, bool *result_out, SiftErrBuf *eb) {
	CF_TRY(eb, *result_out = false;
		foreach_ptr(ForeignKeyCacheInfo, fk, RelationGetFKeyList(heap))
			for (int i = 0; i < fk->nkeys; i++) *result_out |= fk->conkey[i] == (AttrNumber) attno);
}
SiftStatus sift_cm_foreign_probe(SiftErrBuf *eb) { CF_TRY(eb, SIFT_NOTE_FOREIGN_PROBE()); }
void sift_pg_f1_col_jitter(void) { SIFT_COL_JITTER(); }
void sift_pg_f1_cgord_free_cap(bool is_str, uint64 *out_result) { *out_result = SIFT_CGORD_FREE_CAP(is_str); }
void sift_pg_f1_cgord_mem_cap(bool non_c_str, uint64 rows, uint64 *out_result) { *out_result = SIFT_CGORD_MEM_CAP(non_c_str, rows); }
void sift_pg_f1_lane_room(int64 buf, uint64 *out_result) { *out_result = SiftLaneRoom(BufferGetPage((Buffer) buf)); }
SiftStatus sift_cpg_store_new_gen(Relation index, uint64 *out, SiftErrBuf *err) { CF_TRY(err, *out = sift_store_new_gen(index)); }
SiftStatus sift_cpg_rel_must_exist(Oid oid, Oid *out, SiftErrBuf *err) { CF_TRY(err, *out = sift_rel_must_exist(oid)); }
SiftStatus sift_cpg_dir_read(Relation rel, SiftDirSnapshot **snap_out, SiftSegEntry **segs_out, int *nsegs_out, uint64 *ver_out, SiftMetaPageData **meta_out, SiftErrBuf *err) {
	CF_TRY(err, SiftDirSnapshot *s = sift_dir_read(rel);
		if (snap_out) *snap_out = s; if (segs_out) *segs_out = s->segs; if (nsegs_out) *nsegs_out = s->nsegs; if (ver_out) *ver_out = s->version; if (meta_out) *meta_out = &s->meta;);
}
int sift_cpg_xid_state(TransactionId xid) { return (int)sift_xid_state(xid); }
SiftStatus sift_cm_check_acl(uint64 u0, bool m, SiftErrBuf *eb) { CF_TRY(eb, SiftApiAm am; Oid r = (Oid) u0; if (get_rel_relkind(r) != '\0' && sift_api_am_by_oid(get_rel_relam(r), &am)) (void)(m ? (sift_check_maintain(r), 0) : (sift_check_inspect(r), 0))); }
SiftStatus sift_cm_derived_am(uint64 o, uint64 *u1, bool *b0, SiftErrBuf *eb) { CF_TRY(eb, Oid am = sift_relid_relam((Oid) o); (*u1 = am), (*b0 = sift_am_oid_is_derived(am))); }
SiftStatus sift_cm_index_column(void *idx, int64 *r, SiftErrBuf *eb) { CF_TRY(eb, (*r = sift_conn_index_column(idx, (AttrNumber) *r))); }
SiftStatus sift_cm_journal_state(uint64 u0, void *idx, bool b0, void *heap, uint64 *u1, bool *b1, int64 *i1, uint64 *u2, SiftErrBuf *eb) {
	CF_TRY(eb, SiftErrCtx ctx; const SiftColJournalOps *j = sift_col_ops_of_major((uint16) u0)->journal; uint64 lin = 0, recs = 0; SiftConnStamp st;
		sift_errctx_push_diagnostic(&ctx, RelationGetRelid((Relation) idx));
		(void)(b0 ? (*u1 = j->fill(idx, heap)) : ((*b1 = j->state(idx, &lin, &recs)), (*i1 = (int) j->take(heap, idx, GetTransactionSnapshot(), &st)), (*u1 = lin), (*u2 = recs)));
		sift_errctx_pop(&ctx));
}
SiftStatus sift_cm_diagnostic_major(void *idx, uint16 *major, SiftErrBuf *eb) { CF_TRY(eb, SiftErrCtx ctx; sift_errctx_push_diagnostic(&ctx, RelationGetRelid((Relation) idx)); *major = sift_col_format_major(idx); sift_errctx_pop(&ctx)); }
SiftStatus sift_cm_major(void *p0, uint64 *r, SiftErrBuf *eb) { CF_TRY(eb, (*r = sift_meta_resolve_major(p0))); }
SiftStatus sift_r3_conn_jrnl_on_try(void *index, bool *out, SiftErrBuf *err) { CF_TRY(err, (*out = !sift_index_quarantined(index) && sift_col_ops(index)->journal->on(index))); }
SiftStatus sift_r3_col_ambeginscan_run_try(void *index, int nkeys, int norderbys, uint32 q, void **out, SiftErrBuf *err) {
	CF_TRY(err, ((sift_index_quarantined(index) ? (sift_quarantine_net(index, q), 0) : 0), (*out = sift_col_ops(index)->ambeginscan(index, nkeys, norderbys))));
}
SiftStatus sift_r3_col_amcanreturn_run_try(void *index, int attno, bool *out, SiftErrBuf *err) { CF_TRY(err, (*out = !sift_index_quarantined(index) && sift_col_ops(index)->amcanreturn(index, attno))); }
SiftStatus sift_cpg_mem_assert(const char *tag, MemoryContext cx, Size budget, SiftErrBuf *err) { CF_TRY(err, SiftMemTracker mt; sift_mem_init_sub(&mt, tag, cx, false, budget); sift_mem_assert_within(&mt);); }
SiftStatus sift_cpg_store_imm_extents(Relation i, const SiftSegEntry *e, int *n, SiftExtent **out, SiftErrBuf *err) { CF_TRY(err, *out = sift_store_immutable_extents(i, e, n)); }
SiftStatus sift_cpg_wt_release(SiftWriteTarget *wt, SiftExtent *rel, int nrel, SiftErrBuf *err) { CF_TRY(err, sift_wt_release(wt, rel, nrel)); }
SiftStatus sift_cpg_maint_lock(Relation rel, bool wait, bool *out, SiftErrBuf *err) { SIFT_LEAF_TRY(bool got = sift_maint_lock(rel, wait); if (out) *out = got;); }
SiftStatus sift_cpg_maint_unlock(Relation rel, SiftErrBuf *err) { CF_TRY(err, sift_maint_unlock(rel)); }
void sift_cpg_dir_free(SiftDirSnapshot *snap) { if (snap) sift_dir_free(snap); }
void sift_cpg_wt_expect(SiftWriteTarget *wt, uint64 bytes) { sift_wt_expect(wt, bytes); }
SiftStatus sift_cpg_log_maint(Relation i, const char *w, TimestampTz s, int64 r, int64 b, SiftErrBuf *err) { CF_TRY(err, sift_log_maint(i, w, s, r, b)); }
const SiftSegEntry *sift_cpg_tomb_find_seg(const SiftDirSnapshot *snap) { return sift_tomb_find_seg(snap); }
SiftStatus sift_cpg_tomb_append(Relation r, SiftTombLog *l, uint64 k, TransactionId x, CommandId c, uint8 kd, uint16 f, uint32 v, SiftErrBuf *err) { CF_TRY(err, sift_tomb_append(r, l, k, x, c, kd, f, v)); }
SiftStatus sift_cpg_tomb_set_chan(Relation r, SiftTombLog *l, const SiftTombChan *ch, SiftErrBuf *err) { CF_TRY(err, sift_tomb_set_chan(r, l, ch)); }
SiftStatus sift_r3_require_stats_reader(const char *what, SiftErrBuf *err) { CF_TRY(err, sift_require_stats_reader(what)); }
SiftStatus sift_r3_conn_specs_try(void *index, void **out_specs, SiftErrBuf *err) { CF_TRY(err, (*out_specs = sift_conn_specs(index))); }
SiftStatus sift_r3_lock_log_waiting_try(uint32 relid, int count, const char *detail, SiftErrBuf *err) { CF_TRY(err, ereport(LOG, (errmsg("waiting for %d active writer(s) on %s: %s", count, sift_rel_label((Oid) relid), detail)))); }
SiftStatus sift_cm_option_notice(const void *n, const void *o, SiftErrBuf *eb) { CF_TRY(eb, (void)(n ? sift_relopt_alias_notice(o, n) : sift_relopt_removed_notice(o), 0)); }
SiftStatus sift_r3_col_ambuild_run_try(void *p0, void *heap, void *p2, void *p3, void **out_res, SiftErrBuf *err) {
	CF_TRY(err, const SiftColFormatOps *ops = p0; IndexInfo *info = p3;
		if (info->ii_Concurrent && ops->major == SIFT_FORMAT_MAJOR && OidIsValid(sift_col_ric_origin(p2)))
			ereport(NOTICE, (errmsg("sift_col index \"%s\" will stay in Format 1", sift_col_final_name(p2))));
		(*out_res = ops->ambuild(heap, p2, info)), sift_tbl_track_reindex_build(RelationGetRelid((Relation) p2), info->ii_Concurrent));
}
SiftStatus sift_cm_estimate_cost(void *p1, void *st, void *tot, void *sel, void *cor, uint64 u0, void *root, double lc, SiftErrBuf *eb) {
	CF_TRY(eb, IndexPath *path = p1; Relation idx = index_open(path->indexinfo->indexoid, AccessShareLock);
		bool q = sift_quarantine_cost(idx, path->indexinfo->pages, st, tot, sel, cor, (double *) (uintptr_t) u0);
		const SiftColFormatOps *iops = q ? NULL : sift_col_ops(idx); index_close(idx, NoLock);
		if (!q) (void)(iops->amcostestimate(root, path, lc, st, tot, sel, cor, (double *) (uintptr_t) u0), (path->path.pathkeys == NIL ? (*(double *) cor = 0.0) : 0.0)));
}
