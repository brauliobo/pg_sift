/*
 * src/host_pg/f1_leaf_a3.c - Thin SIFT_HOST_TRY-guarded PG C-API leaf dispatcher,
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
#include "agg/stats.h"
#include "col/am/conn_route.h"
#include "col/am/int.h"
#include "col/api/ident.h"
#include "col/cluster.h"
#include "col/f1/build.h"
#include "col/f1/conn/conn.h"
#include "col/f1/maint/int.h"
#include "col/f1/rel_ops.h"
#include "col/hll.h"
#include "col/track_hear.h"
#include "core/bounds.h"
#include "core/cachebudget.h"
#include "core/check.h"
#include "core/f1/dirchain/dirchain.h"
#include "core/maint/vacuum.h"
#include "core/ring.h"
#include "table/f1/table.h"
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
typedef struct SiftF1APgReq
{
	void	   *p[12];
	uint64		u64[6];
	int64		i64[4];
	double		f64[4];
	uint32		u32[6];
	int32		i32[6];
	bool		b[6];
} SiftF1APgReq;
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
SiftStatus
sift_f1a3_op(uint32 op, SiftF1APgReq *r, SiftErrBuf *err)
{
	SiftStatus	st;
	SIFT_HOST_TRY(err, st)
	{
		int32		k = r->i32[0];
		if (op == 0)
			r->b[0] = k == 0 ? SearchSysCacheExists1(RELOID, ObjectIdGetDatum(r->u32[0])) : k == 1 ? (get_rel_relkind(r->u32[0]) == RELKIND_RELATION && get_rel_namespace(r->u32[0]) == r->u32[1]) : k == 2 ? sift_col_list_has(r->p[0], r->p[1]) : k == 3 ? sift_col_paths_redecide(r->p[0]) : k == 4 ? sift_scope_stamp_key(r->p[0]) : k == 5 ? sift_cschema_same_leaves(r->p[0], r->p[1], RelationGetDescr((Relation) r->p[2])) : k == 6 ? sift_col_def_shape_start(r->p[0], r->i32[2]) : k == 7 ? sift_col_def_has_kinds(r->p[0]) : k == 8 ? list_member_oid(r->p[0], r->u32[0]) : k == 9 ? sift_cseg_keyed(r->p[1]) : k == 10 ? sift_seg_is_wbuf(r->p[1]) : sift_tbl_is_table(r->p[0]);
		else if (op == 1)
		{
			Relation	rel = r->p[0];
			r->u32[0] = RelationGetRelid(rel);
			r->u32[1] = rel->rd_locator.relNumber;
			r->u32[2] = RelationGetNamespace(rel);
			r->u32[3] = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(r->u32[0]));
			r->u32[4] = rel->rd_index ? rel->rd_index->indrelid : InvalidOid;
			r->u32[5] = (rel->rd_index && rel->rd_opcintype) ? rel->rd_opcintype[0] : InvalidOid;
			r->i32[1] = rel->rd_rel->relkind;
			r->i32[2] = rel->rd_index ? rel->rd_index->indnatts : RelationGetNumberOfAttributes(rel);
			r->i32[3] = rel->rd_index ? IndexRelationGetNumberOfKeyAttributes(rel) : 0;
			r->p[1] = (void *) RelationGetRelationName(rel);
			r->p[2] = (void *) sift_namespace_name(r->u32[2]);
			r->p[3] = rel->rd_index ? rel->rd_index->indkey.values : NULL;
			r->p[4] = rel->rd_opfamily;
			r->p[5] = rel->rd_indcollation;
			r->p[6] = rel->rd_index ? (void *) RelationGetIndexPredicate(rel) : NULL;
			r->b[0] = rel->rd_index ? sift_index_known_out(rel) : false;
			r->b[1] = rel->rd_rel->relam == HEAP_TABLE_AM_OID;
			r->b[2] = rel->rd_index ? rel->rd_index->indisvalid : false;
			r->b[3] = rel->rd_index ? rel->rd_index->indisunique : false;
			r->b[4] = sift_col_is_index(rel);
			r->b[5] = rel->rd_index ? sift_index_ready(rel) : false;
			r->u64[0] = rel->rd_rel->relam;
		}
		else if (op == 2)
		{
			if (k <= 9)
				r->p[1] = k == 0 ? (void *) format_type_be(r->u32[0]) : k == 1 ? (void *) get_attname(r->u32[0], (AttrNumber) r->i32[2], r->b[0]) : k == 2 ? (void *) sift_col_track_deaf(r->p[0]) : k == 3 ? (void *) sift_col_open_heap_briefly(r->p[0], AccessShareLock, r->p[2]) : k == 4 ? (void *) sift_col_peer_open(r->u32[0]) : k == 5 ? (void *) sift_col_index_ref(r->p[0]) : k == 6 ? (void *) sift_col_leaf_name(r->p[0], r->p[2]) : k == 7 ? (void *) RelationGetIndexList(r->p[0]) : k == 8 ? list_nth(r->p[0], r->i32[2]) : (void *) lcons_oid(r->u32[0], get_partition_ancestors(r->u32[0]));
			else if (k <= 15)
				(k == 10 ? (void) (r->i32[2] = get_attnum(r->u32[0], r->p[0])) : k == 11 ? (void) (r->i32[2] = list_length(r->p[0])) : k == 12 ? (void) (r->i32[2] = (int32) sift_col_sketch_columns(r->p[0], r->p[1])) : k == 13 ? (void) (r->u32[1] = get_opcode(get_opfamily_member(r->u32[0], r->u32[2], r->u32[2], (StrategyNumber) r->i32[2]))) : k == 14 ? (void) (r->u32[1] = RelationGetNumberOfBlocks(r->p[0])) : (void) (r->u32[1] = list_nth_oid(r->p[0], r->i32[2])));
			else
				(k == 16 ? sift_col_set_option(r->p[0], r->p[2], r->p[3]) : k == 17 ? sift_col_peer_close(r->p[0]) : list_free(r->p[0]));
		}
		else if (op == 3)
		{
			HeapTuple	tp = r->b[0] ? SearchSysCache1(INDEXRELID, ObjectIdGetDatum(r->u32[0])) : r->b[3] ? SearchSysCache2(ATTNUM, ObjectIdGetDatum(r->u32[0]), Int16GetDatum(k)) : SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(r->u32[0]), Int16GetDatum(k), BoolGetDatum(false));
			r->b[1] = HeapTupleIsValid(tp);
			r->i32[2] = InvalidAttrNumber;
			if (r->b[1])
			{
				if (r->b[0])
				{
					Form_pg_index ix = (Form_pg_index) GETSTRUCT(tp);
					if (ix->indisvalid && ix->indisunique && ix->indimmediate && ix->indnkeyatts == 1 && ix->indnatts == 1 && ix->indkey.values[0] > 0 && heap_attisnull(tp, Anum_pg_index_indpred, NULL))
						r->i32[2] = ix->indkey.values[0];
					r->b[2] = ix->indisprimary;
				}
				else if (r->b[3])
					r->b[2] = ((Form_pg_attribute) GETSTRUCT(tp))->attnotnull;
				else
					r->f64[0] = ((Form_pg_statistic) GETSTRUCT(tp))->stadistinct;
				ReleaseSysCache(tp);
			}
		}
		else if (op == 4)
		{
			Relation	rel = r->p[0];
			TupleDesc	desc = RelationGetDescr(rel);
			r->b[0] = false;
			r->b[1] = true;
			r->i32[2] = desc->natts;
			if (k > 0 && k <= desc->natts)
			{
				Form_pg_attribute a = TupleDescAttr(desc, k - 1);
				r->u32[0] = a->atttypid;
				r->u32[1] = a->attcollation;
				r->i32[3] = a->attlen;
				r->b[3] = a->attbyval;
				r->b[0] = !a->attisdropped && a->attnotnull && sift_att_notnull_validated(RelationGetRelid(rel), (AttrNumber) k);
				r->b[1] = (a->atttypid == TEXTOID || a->atttypid == VARCHAROID) ? get_collation_isdeterministic(a->attcollation) : true;
				r->p[1] = r->b[2] ? (void *) pstrdup(NameStr(a->attname)) : (void *) NameStr(a->attname);
			}
		}
		else if (op == 5)
		{
			Relation	rel = r->p[0];
			if (k == 0)
			{
				const SiftColOptions *opt = sift_col_options(rel);
				r->p[1] = opt->ko_lead ? (void *) ((const char *) opt + opt->ko_lead) : NULL;
				r->p[2] = opt->ko_last ? (void *) ((const char *) opt + opt->ko_last) : NULL;
				r->i32[2] = (int) opt->dict_lookup;
				r->i32[3] = opt->ko_n;
				r->u32[0] = (uint32) opt->superunit;
				r->u32[1] = ((uint32) opt->ko_flags[0]) | ((uint32) opt->ko_flags[1] << 8) | ((uint32) opt->ko_flags[2] << 16) | ((uint32) opt->ko_flags[3] << 24);
				r->u32[2] = sift_col_building;
				r->u32[3] = GetTopTransactionIdIfAny();
				r->b[0] = opt->cube_minmax;
				r->b[1] = opt->cluster_advice;
				r->b[2] = opt->key_table;
				r->b[3] = opt->array_lengths == SIFT_COL_ARRLEN_ON;
			}
			else if (k == 1)
			{
				int32		w = r->i32[2];
				r->p[1] = (void *) (w == 0 ? sift_col_options_row_key(rel) : w == 1 ? sift_col_options_point_tid_columns(rel) : w == 2 ? sift_col_options_key_order(rel) : w == 3 ? sift_col_options_hll_columns(rel) : w == 4 ? sift_col_options_count_columns(rel) : w == 5 ? sift_col_options_key_cut(rel) : w == 6 ? sift_col_options_preagg(rel) : w == 7 ? sift_col_options_rollup_leaves(rel) : w == 8 ? sift_col_options_rollup_columns(rel) : w == 9 ? sift_col_options_calendar_columns(rel) : w == 10 ? sift_col_options_key_columns(rel) : w == 11 ? sift_col_options_order_array_columns(rel) : w == 12 ? sift_col_options_order_layout(rel) : w == 13 ? sift_col_options_order_array_group(rel) : sift_col_options_sketches(rel));
			}
			else if (k == 2)
			{
				SiftColRel *cr = r->b[0] ? sift_col_rel_private(rel, r->p[1]) : (r->p[1] != NULL ? (SiftColRel *) r->p[1] : sift_col_rel(rel));	/* check-memory: allow no lock or catalog read before last use */
				r->p[2] = cr;
				r->p[3] = (void *) cr->schema;
				r->p[4] = cr->f1 ? &cr->f1->pagg : NULL;
				r->p[5] = cr->f1 ? cr->f1->cut : NULL;
				r->p[6] = cr->f1 ? &cr->f1->ncut : NULL;
				r->p[7] = cr->first;
				r->p[8] = cr->ret;
				r->p[9] = cr->scope_leaf;
				r->p[10] = cr->scope_cols;
				r->p[11] = cr->f1 ? (void *) cr->f1->policy : NULL;
				r->u32[1] = cr->f1 ? (uint32) cr->f1->nconn : 0;
				r->i32[2] = cr->rowkey_attno;
				r->i32[3] = cr->nscope;
				r->i32[4] = cr->natts;
				r->i32[5] = cr->schema->ncols;
				r->u32[0] = cr->f1 ? (uint32) cr->f1->ncut : 0;
				r->b[1] = cr->out;
				r->b[2] = cr->track;
				r->b[3] = cr->rowkey;
				r->b[4] = cr->stale;
				r->b[5] = sift_col_key_cut(cr);
			}
			else if (k == 4)
			{
				SiftColRel *cr = sift_col_rel(rel);	/* check-memory: allow no lock or catalog read before last use */
				r->p[1] = (void *) cr->meta.cols;
				r->p[2] = cr->first;
				r->p[3] = cr->nleaves;
				r->p[4] = cr->name;
				r->p[5] = cr->ret;
				r->i32[2] = cr->natts;
				r->i32[3] = cr->meta.ncols;
				r->b[0] = cr->track;
			}
			else
			{
				const SiftColIndexMeta *d = sift_col_index_defs(rel);
				r->p[1] = (void *) d;
				r->i32[2] = d->ncols;
			}
		}
		else if (op == 6)
		{
			SiftDirSnapshot *snap = k == 0 ? sift_dir_read(r->p[0]) : k == 1 ? sift_col_dir_read(r->p[0], r->b[0]) : k == 3 ? (r->b[1] ? sift_dir_read_segs(r->p[0]) : sift_col_dir_read_segs(r->p[0], r->b[0])) : k == 5 ? (SiftDirSnapshot *) r->p[0] : NULL;
			SiftDirSnapshot *sdir = NULL;
			if (k == 2)
				sift_col_dir_read_families(r->p[0], &snap, &sdir);
			else if (k == 4)
				r->u32[0] = r->b[0] ? ((const SiftDirSnapshot *) r->p[0])->version : sift_dir_version(r->p[0]);
			if (snap != NULL)
			{
				r->p[1] = snap;
				r->p[2] = snap->segs;
				r->p[5] = &snap->meta;
				r->i32[2] = snap->nsegs;
				r->i32[3] = snap->nchain;
				r->u32[0] = snap->version;
				r->u32[1] = snap->meta.flags;
				r->u32[2] = snap->nchain > 0 ? snap->chain[0] : InvalidBlockNumber;
				r->u64[0] = snap->meta.ndocs;
				r->u64[1] = snap->meta.inserted;
			}
			if (sdir != NULL)
			{
				r->p[3] = sdir;
				r->p[4] = sdir->segs;
				r->i32[4] = sdir->nsegs;
			}
		}
		else if (op == 7)
		{
			if (k == 0)
				r->i64[0] = (int64) sift_store_free_stats(r->p[0]).blocks;
			else if (k == 1)
				r->b[0] = sift_store_meta_peek(r->p[0], &r->u32[0], &r->u32[1]);
			else if (k == 2)
				(r->b[0] ? sift_store_verify(r->p[0]) : r->b[1] ? sift_lane_alter_refuse(r->p[0], r->p[1]) : sift_store_rekey_layout(r->p[0], r->u32[0]));
			else if (k == 3)
				r->b[0] = r->b[1] ? sift_segs_have_layout(r->p[0], r->i32[2]) : sift_dir_layout_differs(r->p[0], r->u32[0]);
			else if (k == 4)
			{
				SiftSegEntry *segs;
				SiftDirChain ch;
				SiftDirPart *parts = NULL;
				(void) sift_dirchain_read(r->p[0], r->u32[0], r->u32[1], 0, &segs, &ch);
				r->i32[2] = sift_dirchain_parts(&ch, &parts);
				r->p[1] = parts;
			}
			else if (k == 5)
			{
				SiftSegEntry seg = sift_tomb_new_segment(r->p[0], SIFT_SEG_TOMB, SIFT_COL_FORMAT_ROWKEY);
				sift_dir_update(r->p[0], &(SiftDirChange) {.fn = f1a3_add_log_seg, .arg = &seg, .nadd = 1, .extra = InvalidBuffer});
			}
			else
			{
				const SiftSegHeaderData *h = r->p[0];
				uint64		sum = 0;
				for (uint32 i = 0; i < h->nextents; i++)
					sum += h->extents[i].nblocks;
				r->u64[0] = sum;
			}
		}
		else if (op == 8)
		{
			if (k <= 4)
				r->p[0] = k == 0 ? (void *) sift_col_open_inspect(r->u32[0], NULL) : k == 1 ? (void *) relation_open(r->b[0] ? sift_rel_must_exist(r->u32[0]) : r->u32[0], r->i32[2]) : k == 2 ? (void *) table_open(r->u32[0], r->i32[2]) : k == 3 ? (void *) index_open(r->u32[0], r->i32[2]) : (void *) try_relation_open(r->u32[0], r->i32[2]);
			else if (k <= 7)
				(k == 5 ? relation_close : k == 6 ? index_close : table_close)(r->p[0], r->i32[2]);
			else if (k == 8)
				(r->b[0] ? sift_inspect_require_ready(r->p[0]) : r->b[1] ? sift_check_inspect(r->u32[0]) : sift_check_maintain(r->u32[0]));
			else
				(r->b[0] ? LockPage : UnlockPage)(r->p[0], SIFT_MAINT_LOCK_BLKNO, ShareLock);
		}
		else if (op == 9)
		{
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
				MemoryContext cx = k == 4 ? ((EState *) r->p[0])->es_query_cxt : CurrentMemoryContext;
				R3LogPin   *p = MemoryContextAlloc(cx, sizeof(R3LogPin) + sizeof(uint64));
				*(uint64 *) (p + 1) = r->u64[0];
				p->relid = r->u32[0];
				p->cb = (MemoryContextCallback) {k == 4 ? f1a3_stmt_done_cb : f1a3_tl_unpin_cb, k == 4 ? (void *) (p + 1) : (void *) p, NULL};
				MemoryContextRegisterResetCallback(cx, &p->cb);
			}
		}
		else if (op == 10)
		{
			if (k <= 3)
				r->p[2] = k == 0 ? (r->b[1] ? (void *) sift_mem_allocset_create(r->p[0], r->p[1]) : (void *) AllocSetContextCreateInternal(r->p[0] ? r->p[0] : CurrentMemoryContext, r->p[1], r->b[0] ? ALLOCSET_SMALL_MINSIZE : ALLOCSET_DEFAULT_MINSIZE, r->b[0] ? ALLOCSET_SMALL_INITSIZE : ALLOCSET_DEFAULT_INITSIZE, r->b[0] ? ALLOCSET_SMALL_MAXSIZE : ALLOCSET_DEFAULT_MAXSIZE)) : k == 1 ? (void *) sift_cache_create_context_in(CurrentMemoryContext, r->p[1]) : k == 2 ? (void *) (r->b[0] ? CurrentMemoryContext : MemoryContextSwitchTo(r->p[0])) : r->b[0] ? (void *) pstrdup(r->p[0]) : r->b[1] ? repalloc(r->p[0], (Size) r->u64[0]) : (pfree(r->p[0]), NULL);
			else if (k == 4)
				r->i64[0] = (int64) MemoryContextMemAllocated(r->p[0], r->b[0]);
			else
				(r->b[0] ? MemoryContextDelete : MemoryContextReset)(r->p[0]);
		}
		else if (op == 11)
		{
			if (k == 0)
			{
				FunctionCallInfo fcinfo = r->p[0];
				if (r->b[0])
					r->u32[0] = PG_GETARG_OID(0);
				if (r->b[1])
					r->i64[0] = PG_GETARG_INT64(1);
				if (r->b[2])
					r->f64[0] = PG_GETARG_FLOAT8(1);
				if (r->b[3])
					r->b[4] = PG_GETARG_BOOL(1);
				if (r->b[5])
				{
					InitMaterializedSRF(fcinfo, 0);
					r->p[1] = fcinfo->resultinfo;
				}
			}
			else if (k == 1)
			{
				ReturnSetInfo *rsi = r->p[0];
				const char *leaf = r->p[2];
				Datum		v[3] = {CStringGetTextDatum((const char *) r->p[1]), leaf ? CStringGetTextDatum(leaf) : (Datum) 0, Int64GetDatum(r->i64[0])};
				bool		nulls[3] = {false, leaf == NULL, false};
				tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
			}
			else if (k == 2)
				sift_col_emit_clustering_row(r->p[0], r->p[1], r->i32[2], r->p[2], r->i64[0], r->p[3], r->b[0]);
			else
				r->b[0] = r->b[1] ? (tuplestore_rescan(r->p[0]), true) : tuplestore_gettupleslot(r->p[0], true, false, r->p[1]);
		}
		else if (op == 12)
		{
			if (k == 0)
			{
				r->i64[1] = r->i64[0];
#ifdef SIFT_TESTING
				if (r->p[0] != NULL)
				{
#define X(id, macro, file, value, unit, what, behaviour, setting, hooked) if (strcmp((const char *) r->p[0], #id) == 0) r->i64[1] = sift_limit_eff[SIFT_LIM_##id];
					SIFT_LIMITS(X)
#undef X
				}
#endif
			}
			else if (k == 1)
				sift_phase_visit(sift_resource_id(core_cache_eviction, leaf_evict_all_visits, count));
			else if (k == 2)
				ereport(r->b[0] ? ERROR : NOTICE, (r->b[0] ? errcode(r->i32[2]) : 0, errmsg("%s", (const char *) r->p[0]), r->p[1] ? errdetail("%s", (const char *) r->p[1]) : 0, r->p[2] ? errhint("%s", (const char *) r->p[2]) : 0));
			else if (k == 3 && r->b[0])
				SIFT_CORRUPT((Relation) r->p[0], "%s", (const char *) r->p[1]);
			else if (k == 3)
				sift_col_option_error(r->p[0], r->p[1], r->p[2]);
			else
				r->u32[0] = hash_bytes((const unsigned char *) r->p[0], (int) r->i32[2]);
		}
		else if (op == 13)
		{
			if (k == 0 || k == 1)
			{
				SiftColRel *rel = r->p[1];
				if (k == 0)
				{
					rel->f1 = palloc0(sizeof(SiftColF1Rel));
					r->i32[2] = sift_conn_leaves(r->p[0], r->p[2], r->i32[3], r->i32[4], rel->f1->conn_found, &rel->f1->nconn);
				}
				else
				{
					rel->f1->policy = palloc(rel->schema->ncols * sizeof(SiftCcPolicy));
					sift_col_parse_compression(r->p[0], r->p[2], rel->schema->ncols, rel->f1->policy);
				}
			}
			else if (k == 2)
				r->p[4] = (void *) sift_hll_spec_parse(r->p[0], r->p[1], r->p[2], r->p[3]);
			else if (k == 3)
			{
				const char *p = r->p[0];
				r->p[1] = sift_ident_take(&p, ",");
				r->p[0] = (void *) p;
			}
			else if (k == 4 || k == 5)
				(k == 4 ? (sift_col_alter_reconcile(r->p[0]), sift_list_lookup_format1(r->p[0])) : sift_conn_route_check_parents(r->p[0], r->p[1], SIFT_FORMAT_MAJOR));
			else if (k == 6)
			{
				SiftColIndexMeta *m = palloc(sizeof(SiftColIndexMeta));
				*m = *sift_col_index_defs(r->p[0]);
				m->cols = sift_col_rel_private(r->p[0], CurrentMemoryContext)->meta.cols;
				r->p[1] = m;
				r->p[2] = &m->stats;
				r->u32[0] = m->heapoid;
			}
			else if (k == 7)
			{
				SiftColIndexStats *ms = r->p[2];
				BlockNumber rp = RelationGetNumberOfBlocks(r->p[0]);
				BlockNumber vis = 0;
				BlockNumber cln = 0;
				ms->heap_pages = rp;
				sift_vis_count(r->p[0], rp, &vis, &cln);
				ms->allvisible_frac = rp > 0 ? (double) vis / rp : 0;
				ms->clean_frac = rp > 0 ? (double) cln / ((rp + SIFT_SB_PAGES - 1) / SIFT_SB_PAGES) : 0;
			}
			else
				sift_cwbuf_summary(r->p[0], r->p[1], &r->u64[0], &r->u64[1]);
		}
		else if (op == 14)
		{
			if (k < 5)
				r->u32[0] = k == 0 ? GetCurrentCommandId(true) : k == 1 ? GetCurrentTransactionId() : k == 2 ? GetCurrentSubTransactionId() : k == 3 ? ReadNextTransactionId() : GetOldestNonRemovableTransactionId(NULL);
			else
				r->b[0] = TransactionIdIsCurrentTransactionId(r->u32[0]);
		}
		else if (op == 15)
		{
			if (k == 0)
				r->b[0] = sift_cwbuf_pending(&r->u32[0]);
			else if (k == 1)
				r->b[0] = sift_quarantine_run(r->p[0], SIFT_SKIP_WRITE, r->i32[2] == 0 ? f1a3_flush_index : f1a3_dead_keys_cb, r->p[1]);
			else if (k == 2)
				(r->b[0] ? sift_quarantine_stopped(r->p[0], SIFT_SKIP_WRITE) : r->b[1] ? sift_col_maint_tick(r->u32[0], 0) : sift_conn_added_row(r->p[0], r->p[1], r->p[2], r->p[3]));
			else if (k == 3)
			{
				SiftColRel *rel = r->p[0];
				SiftColRow	row;
				r->p[4] = sift_col_rel_rowcxt(rel);
				sift_col_make_row(rel, r->p[3], r->p[1], r->p[2], &row, r->p[4]);
				if (!(r->b[0] && sift_cwbuf_pend(r->p[5], &rel->f1->hint, rel->schema, &row, r->u32[0], r->b[1], &r->b[2])))
					r->b[2] = sift_cwbuf_append(r->p[5], &rel->f1->hint, rel->schema, &row, r->u32[0], r->b[1]);
				MemoryContextReset(r->p[4]);
				if (r->b[2])
					sift_col_maint_after_seal(r->p[5]);
				if (sift_cwbuf_arena_gc_wanted())
					sift_cwbuf_arena_gc();
			}
			else if (k == 4)
			{
				r->b[0] = sift_col_wbuf_ref;
				r->b[1] = sift_col_journal_validating;
				r->b[2] = r->p[0] ? sift_conn_journal_on(r->p[0]) : false;
			}
			else
			{
				TombFlushArg f = {r->p[0], r->p[1], r->i32[2]};
				sift_quarantine_run(r->p[0], SIFT_SKIP_WRITE, f1a3_append_held, &f);
			}
		}
		else if (op == 16)
		{
			if (k == 0)
			{
				QueryDesc  *qd = r->p[0];
				PlannedStmt *ps = qd->plannedstmt;
				r->p[1] = qd->estate;
				r->p[2] = ps->planTree;
				r->p[3] = ps->subplans;
				r->p[4] = ps;
				r->b[0] = ps->commandType != CMD_SELECT || ps->hasModifyingCTE;
				r->b[1] = ps->commandType == CMD_DELETE || ps->hasModifyingCTE;
			}
			else if (k == 1)
			{
				ModifyTable *mt = (r->p[0] != NULL && IsA(r->p[0], ModifyTable)) ? (ModifyTable *) r->p[0] : NULL;
				r->b[0] = mt != NULL && mt->onConflictAction != ONCONFLICT_NONE;
				r->b[1] = mt != NULL && (mt->operation == CMD_UPDATE || mt->operation == CMD_MERGE || mt->onConflictAction == ONCONFLICT_UPDATE);
				r->u32[0] = mt != NULL && mt->operation == CMD_INSERT && mt->onConflictAction == ONCONFLICT_UPDATE ? rt_fetch(mt->nominalRelation, ((PlannedStmt *) r->p[1])->rtable)->relid : InvalidOid;
			}
			else if (k == 2)
			{
				PlannedStmt *ps = r->p[0];
				int			n = sift_result_rel_count(ps);
				Oid		   *arr = n > 0 ? palloc(n * sizeof(Oid)) : NULL;
				int			i = 0;
				if (n > 0)
					sift_result_rel_collect(ps, arr, i);
				r->p[1] = arr;
				r->i32[2] = n;
			}
			else if (k == 3)
			{
				r->b[0] = IsTransactionState() && ActivePortal != NULL;
				r->b[1] = r->b[0] && list_length(ActivePortal->stmts) == 1 && !(error_context_stack != NULL && error_context_stack->previous != NULL);
				r->u32[0] = InvalidOid;
				if (r->b[1])
				{
					PlannedStmt *ps = linitial_node(PlannedStmt, ActivePortal->stmts);
					if (ps->utilityStmt != NULL && IsA(ps->utilityStmt, CopyStmt) && ((CopyStmt *) ps->utilityStmt)->is_from)
						r->u32[0] = RangeVarGetRelid(((CopyStmt *) ps->utilityStmt)->relation, NoLock, true);
				}
			}
			else
			{
				Relation	tr = NULL;
				SysScanDesc sc = sift_host_oid_scan_begin(TriggerRelationId, TriggerRelidNameIndexId, Anum_pg_trigger_tgrelid, r->u32[0], &tr);
				HeapTuple	tp;
				bool		found = false;
				while (!found && HeapTupleIsValid(tp = systable_getnext(sc)))
				{
					int16		t = ((Form_pg_trigger) GETSTRUCT(tp))->tgtype;
					found = TRIGGER_FOR_BEFORE(t) && !TRIGGER_FOR_ROW(t) && TRIGGER_FOR_INSERT(t);
				}
				systable_endscan(sc);
				table_close(tr, AccessShareLock);
				r->b[0] = found;
			}
		}
		else if (op == 17)
		{
			if (k == 0)
			{
				MemoryContext cxt = sift_cache_create_context("sift cache tombstone log");
				SiftDirSnapshot **ds = MemoryContextAllocZero(cxt, sizeof(SiftDirSnapshot *));
				SiftTombLog *log = MemoryContextAllocZero(cxt, sizeof(SiftTombLog));
				sift_tomb_init(log, cxt, ds);
				log->spill = true;
				r->p[0] = cxt;
				r->p[1] = log;
				r->p[2] = ds;
			}
			else if (k == 1)
			{
				SiftTombLog *log = r->p[2];
				SiftMemTracker mt;
				sift_mem_init_sub(&mt, "col_tomb_log", r->p[1], false, sift_cache_limit_bytes() + SIFT_MEM_MIN_QUERY_BYTES);
				if (log->gen != 0 && log->gen != r->u64[0])
					sift_tomb_forget(log);
				(r->b[0] ? sift_tomb_sync : sift_tomb_sync_header)(r->p[0], log);
				sift_mem_assert_within(&mt);
				sift_cache_commit();
			}
			else if (k == 2)
			{
				SiftTombLog *log = r->p[0];
				r->b[0] = log->keys_cover;
				r->u64[0] = log->keys.lineage;
				r->u32[0] = log->keys.trim;
				r->u32[1] = log->keys.flags;
				r->u32[2] = log->dvecs;
				r->u32[3] = log->chan.base_xid;
				r->u32[4] = log->chan.flags;
			}
			else if (k == 3)
			{
				SiftTombLog *log = r->p[1];
				if (r->b[0])
				{
					SiftTombKeys tk = log->keys;
					tk.trim = r->u32[0];
					sift_tomb_set_keys(r->p[0], log, &tk);
				}
				else
				{
					SiftTombChan ch = r->b[1] ? (SiftTombChan) {0} : log->chan;
					if (!r->b[1])
						ch.base_xid = FrozenTransactionId;
					sift_tomb_set_chan(r->p[0], log, &ch);
				}
			}
			else if (k == 4)
			{
				IndexVacuumInfo *info = r->p[0];
				if (!sift_vacuum_owes(info, f1a3_vac_rebaseline, NULL))
					f1a3_vac_rebaseline(info->index, NULL, info->message_level);
				r->p[1] = info->index;
			}
			else if (k == 5)
			{
				r->p[1] = sift_scope_users(r->u32[0]);
				r->p[2] = sift_conn_children(r->u32[0]);
			}
			else if (k == 6)
			{
				Relation	u = r->p[0];
				SiftScopeSpecs *sp = sift_scope_specs(u);
				int			s = r->i32[2];
				r->b[0] = sp != NULL;
				r->i32[3] = sp ? sp->n : 0;
				r->i32[4] = (sp && s >= 0 && s < sp->n) ? sift_scope_njournals(sp->s[s]) : 0;
				r->i32[5] = u->rd_rel->relam == sift_catalog()->scope_am ? 0 : sift_col_is_index(u) ? (int32) sift_meta_resolve_major(u) : -1;
				if (r->b[1])
					r->b[2] = r->i32[5] == 0 ? sift_scope_am_stamps(u, r->p[1], r->i32[4]) : sift_scope_f2_stamps(u, s, r->p[1], r->i32[4]);
				else if (r->b[2])
					sift_scope_floor_get(r->p[2], s, r->p[1]);
			}
			else if (k == 7)
			{
				int32		m = r->i32[2];
				if (m <= 2)
					(m == 0 ? sift_tomb_key_begin(r->p[0], r->p[1], SIFT_TOMB_KEYS_KEY, CurrentMemoryContext) : m == 1 ? (void) (r->p[1] = (void *) sift_tomb_key_next(r->p[0])) : sift_tomb_key_end(r->p[0]));
				else if (m <= 5)
					(m == 3 ? sift_tomb_each_begin(r->p[0], r->p[1], CurrentMemoryContext) : m == 4 ? (void) (r->p[1] = (void *) sift_tomb_each_next(r->p[0], &r->u32[0])) : sift_tomb_each_end(r->p[0]));
				else if (m <= 8)
					(m == 6 ? sift_tomb_walk_begin(r->p[0], r->p[1]) : m == 7 ? (void) (r->p[2] = sift_tomb_walk_next_rec(r->p[0], r->p[1], &r->u32[0])) : sift_tomb_walk_end(r->p[0]));
				else if (m == 9)
				{
					DropCbCtx	d = {(IndexBulkDeleteCallback) r->p[2], r->p[3], r->p[4]};
					(void) sift_tomb_rewrite_dv(r->p[0], r->p[1], f1a3_drop_keep, f1a3_drop_dv, &d);
				}
				else
					sift_tomb_append_many(r->p[0], r->p[1], r->p[2], r->i32[3]);
			}
			else
			{
				int32		m = r->i32[2];
				if (m == 0)
				{
					uint64		cl = sift_col_dv_fold(r->p[0], r->p[1], r->u32[0]);
					if (r->p[2] != NULL)
						((IndexBulkDeleteResult *) r->p[2])->tuples_removed += (double) cl;
				}
				else if (m <= 4)
					r->p[3] = m == 1 ? (void *) sift_col_dv_settle_begin(r->p[0]) : m == 2 ? (r->b[0] = sift_col_dv_settled(r->p[0], r->p[1], r->u32[0]), NULL) : m == 3 ? (sift_col_dv_settle_end(r->p[0]), NULL) : (void *) sift_col_dead_begin(r->p[0], r->p[1], r->p[2]);
				else if (m == 5)
					(r->b[0] ? sift_col_dead_add(r->p[0], r->u64[0]) : r->b[1] ? sift_col_dead_note_row(r->p[0], r->p[1], (AttrNumber) r->i32[3]) : sift_col_dead_end(r->p[0]));
				else
				{
					ItemPointerData tid;
					sift_key_to_tid(r->u64[0], &tid);
					r->b[0] = ((IndexBulkDeleteCallback) r->p[0])(&tid, r->p[1]);
				}
			}
		}
		else if (op == 18)
		{
			ResourceOwner saved = CurrentResourceOwner;
			if (r->p[0] != NULL)
				CurrentResourceOwner = r->p[0];
			if (k == 0)
				r->p[1] = tuplesort_begin_datum(INT8OID, Int8LessOperator, InvalidOid, false, (int) (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 3) / 1024), NULL, TUPLESORT_NONE);
			else if (k == 1)
				tuplesort_putdatum(r->p[1], Int64GetDatum(r->i64[0]), false);
			else if (k == 2)
				(r->b[0] ? tuplesort_rescan : r->b[1] ? tuplesort_end : tuplesort_performsort)(r->p[1]);
			else if (k == 3)
			{
				Datum		d = 0;
				bool		isn = false;
				r->b[0] = tuplesort_getdatum(r->p[1], true, false, &d, &isn, NULL);
				r->i64[0] = DatumGetInt64(d);
			}
			else if (k == 4)
			{
				AttrNumber	att[] = {1, 2, 3};
				Oid			ops[] = {Int8LessOperator, Int4LessOperator, Int8LessOperator};
				Oid			coll[] = {InvalidOid, InvalidOid, InvalidOid};
				bool		nf[] = {false, false, false};
				Oid			tps[] = {INT8OID, INT4OID, INT8OID, BYTEAOID};
				TupleDesc	desc = CreateTemplateTupleDesc(4);
				bytea	   *img = palloc(VARHDRSZ + (Size) r->u64[0]);
				for (int i = 0; i < 4; i++)
					TupleDescInitEntry(desc, i + 1, "c", tps[i], -1, 0);
				sift_tupdesc_finalize(desc);
				SET_VARSIZE(img, VARHDRSZ + (Size) r->u64[0]);
				r->p[2] = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
				r->p[3] = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
				r->p[4] = img;
				r->p[1] = tuplesort_begin_heap(desc, 3, att, ops, coll, nf, (int) (sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 3) / 1024), NULL, r->b[0] ? TUPLESORT_RANDOMACCESS : TUPLESORT_NONE);
			}
			else if (k == 5)
			{
				TupleTableSlot *put = r->p[2];
				memcpy(VARDATA((bytea *) r->p[3]), r->p[4], (Size) r->u64[0]);
				ExecClearTuple(put);
				put->tts_values[0] = Int64GetDatum(r->i64[0]);
				put->tts_values[1] = Int32GetDatum(r->i32[2]);
				put->tts_values[2] = Int64GetDatum(r->i64[1]);
				put->tts_values[3] = PointerGetDatum(r->p[3]);
				memset(put->tts_isnull, false, 4);
				ExecStoreVirtualTuple(put);
				tuplesort_puttupleslot(r->p[1], put);
			}
			else
			{
				bool		isn = false;
				r->b[0] = tuplesort_gettupleslot(r->p[1], true, false, r->p[2], NULL);
				if (r->b[0])
					memcpy(r->p[3], VARDATA_ANY(DatumGetByteaPP(slot_getattr(r->p[2], 4, &isn))), (Size) r->u64[0]);
			}
			CurrentResourceOwner = saved;
		}
		else if (op == 19)
		{
			if (k == 0)
			{
				VfyShell	sh = {.rs_ctx = r->p[2], .owner = CurrentResourceOwner};
				sift_f1_verify_run(r->p[0], r->p[1], r->b[0], &f1a3_verify_ops, &sh, &sh.snap, &sh.seg, &sh.cxt, &sh.snapshot, &sh.errctx);
			}
			else if (k == 1)
			{
				VfyShell   *sh = r->p[0];
				r->p[1] = sh->rs_ctx;
				r->p[2] = sh->snap;
				r->p[3] = (void *) sh->seg;
				r->p[4] = sh->cxt;
				r->p[5] = sh->snapshot;
				r->p[6] = sh->owner;
			}
			else if (k == 2)
				r->b[0] = sift_check_step(r->p[0], SIFT_CHECK_WHOLE, r->i32[2] == 0 ? f1a3_vfy_part_bounds : r->i32[2] == 1 ? f1a3_vfy_dups : f1a3_vfy_scope, r->p[1]);
			else if (k == 3)
			{
				IndexInfo  *info = BuildIndexInfo(r->p[1]);
				info->ii_Concurrent = true;
				table_index_build_scan(r->p[0], r->p[1], info, true, false, f1a3_vfy_heap_cb, r->p[3], table_beginscan_strat(r->p[0], r->p[2], 0, NULL, true, false));
			}
			else if (k == 4)
			{
				void	   *copy = memcpy(palloc((Size) r->u64[0]), r->p[2], (Size) r->u64[0]);
				sift_col_shape_values(r->p[0], PointerGetDatum(copy), r->p[1]);
				pfree(copy);
			}
			else if (k == 5)
			{
				sift_w128	tot = sift_col_wide_join(r->i64[0], r->i64[1]);
				int64		t;
				int32		d, m;
				sift_col_interval_raw(tot, r->i64[2], &t, &d, &m);
				r->b[0] = sift_col_interval_total(t, d, m) == tot;
			}
			else if (k == 6)
			{
#ifdef SIFT_TESTING
				if (r->p[0] && sift_test_col_verify_inval)
				{
					sift_col_rel_poison(sift_col_rel(r->p[0]));
					RelationCacheInvalidateEntry(RelationGetRelid((Relation) r->p[0]));
				}
#endif
				sift_col_make_row(r->p[1], r->p[2], r->p[3], r->p[4], r->p[5], r->p[6]);
			}
			else
				((VfyShell *) r->p[0])->snap = r->p[1];
		}
		else if (op == 20)
		{
			if (k == 0)
			{
				Buffer		buf = ReadBuffer(r->p[0], r->u32[0]);
				Page		pg;
				ItemId		lp;
				LockBuffer(buf, BUFFER_LOCK_SHARE);
				pg = BufferGetPage(buf);
				lp = PageGetItemId(pg, (OffsetNumber) r->u32[1]);
				r->b[0] = ItemIdIsNormal(lp) && HeapTupleHeaderIsSpeculative((HeapTupleHeader) PageGetItem(pg, lp));
				UnlockReleaseBuffer(buf);
			}
			else if (k == 1)
				(r->b[4] ? (void) (r->i32[2] = DatumGetInt32(FunctionCall2Coll(r->p[0], r->u32[0], (Datum) r->u64[0], (Datum) r->u64[1]))) : (void) (r->b[0] = r->b[1] ? DatumGetBool(FunctionCall2Coll(r->p[0], r->u32[0], (Datum) r->u64[0], (Datum) r->u64[1])) : r->b[2] ? index_fetch_heap(r->p[0], r->p[1]) : r->b[3] ? index_getnext_slot(r->p[0], ForwardScanDirection, r->p[1]) : sift_conn_record(r->p[0], r->u32[0], (Datum) r->u64[0], (uint16) r->u32[1], r->p[1])));
			else if (k == 2)
			{
				TypeCacheEntry *tc = lookup_type_cache(r->u32[0], TYPECACHE_EQ_OPR_FINFO);
				r->p[0] = &tc->eq_opr_finfo;
				r->u32[1] = tc->eq_opr_finfo.fn_oid;
			}
			else if (k == 3)
			{
				if (r->b[0])
				{
					f1a3_probe_snap = *GetLatestSnapshot();
					f1a3_probe_snap.copied = false;
					f1a3_probe_snap.regd_count = 0;
					f1a3_probe_snap.active_count = 0;
					f1a3_probe_snap.curcid = r->u32[0];
					r->p[1] = RegisterSnapshot(&f1a3_probe_snap);
				}
				else if (r->b[1])
					UnregisterSnapshot(r->p[0]);
				else
				{
					InitDirtySnapshot(f1a3_dirty_snap);
					r->p[1] = &f1a3_dirty_snap;
				}
			}
			else if (k == 4)
			{
				IndexScanDesc sc = sift_index_beginscan(r->p[0], r->p[1], r->p[2] ? r->p[2] : SnapshotAny, r->i32[2]);
				r->p[3] = sc;
				r->p[4] = sc->xs_heapfetch;
			}
			else if (k == 5)
			{
				ScanKeyData sk;
				ScanKeyEntryInitialize(&sk, r->i32[2], (AttrNumber) r->i32[3], BTEqualStrategyNumber, r->u32[0], r->u32[1], r->u32[2], (Datum) r->u64[0]);
				index_rescan(r->p[0], &sk, 1, NULL, 0);
			}
			else if (k == 6)
			{
				ItemPointer t = index_getnext_tid(r->p[0], ForwardScanDirection);
				r->b[0] = t != NULL;
				if (t != NULL)
				{
					r->u32[0] = ItemPointerGetBlockNumber(t);
					r->u32[1] = ItemPointerGetOffsetNumber(t);
				}
			}
			else if (k == 7)
				(r->b[0] ? table_index_fetch_end(r->p[0]) : r->b[1] ? ExecDropSingleTupleTableSlot(r->p[0]) : index_endscan(r->p[0]));
			else if (k == 8)
				r->p[1] = r->b[0] ? (void *) MakeSingleTupleTableSlot(RelationGetDescr((Relation) r->p[0]), &TTSOpsMinimalTuple) : r->b[1] ? (void *) table_slot_create(r->p[0], NULL) : r->b[2] ? (void *) accumArrayResult(r->p[0], (Datum) r->u64[0], false, r->u32[0], r->p[1]) : (void *) sift_table_index_fetch_begin(r->p[0]);
			else if (k == 9)
			{
				ItemPointerData tid;
				bool		again = r->b[1];
				bool		dead = false;
				ItemPointerSet(&tid, r->u32[0], (OffsetNumber) r->u32[1]);
				r->b[0] = table_index_fetch_tuple(r->p[0], &tid, r->p[1] ? r->p[1] : SnapshotAny, r->p[2], &again, r->b[2] ? NULL : &dead);
				r->b[1] = again;
			}
			else if (k == 10)
				r->u64[0] = r->b[1] ? (uint64) makeArrayResult(r->p[0], r->p[1]) : (uint64) slot_getattr(r->p[0], (AttrNumber) r->i32[2], &r->b[0]);
			else if (k == 11)
			{
				bool		ft = false;
				HeapTuple	tup = ExecFetchSlotHeapTuple(r->p[0], false, &ft);
				HeapTupleHeader h = tup->t_data;
				r->u32[0] = ItemPointerGetBlockNumber(&h->t_ctid);
				r->u32[1] = ItemPointerGetOffsetNumber(&h->t_ctid);
				r->u32[2] = !(h->t_infomask & HEAP_XMAX_INVALID) && !HEAP_XMAX_IS_LOCKED_ONLY(h->t_infomask) ? HeapTupleHeaderGetUpdateXid(h) : InvalidTransactionId;
				r->u32[3] = HeapTupleHeaderGetCmax(h);
				r->b[0] = HeapTupleHeaderIsHotUpdated(h);
				if (ft)
					heap_freetuple(tup);
			}
			else
			{
				r->b[0] = false;
#ifdef SIFT_TESTING
				r->b[0] = r->i32[2] == 0 ? sift_test_tombs_at_once : r->i32[2] == 1 ? sift_test_no_supersede : r->i32[2] == 2 ? sift_test_supersede_scan : sift_test_col_verify_inval;
#endif
			}
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
