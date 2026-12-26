/*
 * src/host_pg/f1_pg_segments.c - Flat SIFT_HOST_TRY PG C-API leaf dispatcher and
 * callbacks for Format 1 keycols, order/seg_write, scope/conn, and seg.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "access/reloptions.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_statistic.h"
#include "executor/spi.h"
#include "utils/tuplesort.h"
#include "utils/varlena.h"
#include "col/am/conn_route.h"
#include "col/f1/ktab.h"
#include "col/f1/order/bound.h"
#include "col/f1/order/sort.h"
#include "col/f1/seg/int.h"
#include "core/cachebudget.h"
#include "core/hash.h"
#include "core/maint/maint.h"
#include "core/spill_gate.h"
#ifdef SIFT_TESTING
int64		sift_test_cut_sort_rows = 0, sift_test_cut_sort_disk_kb = 0, sift_test_cut_sort_cut = 0, sift_test_cut_probes = 0;
bool		sift_test_col_loose_inputs = false, sift_test_col_merge_eager = false;
int			sift_test_scope_sample_blocks = 0;
uint64		sift_col_gdead_stat[3], sift_test_seg_flip_at = UINT64_MAX;
uint8		sift_test_seg_flip_mask;
int64		sift_col_gorder_decoded, sift_col_gorder_answered;
extern bool sift_test_conn_no_horizon;
#endif
int64		sift_col_probe_dead;
bool		(*sift_gprobe_ok) (SiftColSegment *, GOrdLeaf *, int) = NULL;
void	   *(*sift_gprobe_open) (SiftColSegment *, GOrdLeaf *, int) = NULL;
void		(*sift_gprobe_close) (void *) = NULL;
bool		(*sift_gprobe_key) (void *, uint64, int64 *) = NULL;
typedef struct KeycolsRelInfoC {
	const SiftColSchema *schema;
	const SiftCPaggSpec *pagg;
	bool		key_cut;
	int			ncut, cut[8], indnatts, indnkeyatts;
} KeycolsRelInfoC;
typedef struct SortKeys {
	int64		key[SIFT_COL_CUT_MAX + 1];
	bool		isnull[SIFT_COL_CUT_MAX + 1];
	uint32		ver[2];
} SortKeys;
typedef struct SortPgBundle {
	MemoryContext cx;
	int			nleaf, work_kb;
	AttrNumber	att[SIFT_COL_CUT_MAX + 1];
	TupleDesc	desc;
	Tuplesortstate *ts;
	TupleTableSlot *put, *get;
} SortPgBundle;
typedef struct SiftScopeFillHead {
	SiftColFill hook;
	SiftColFill *conn;
	int			nconn;
	void	   *state;
} SiftScopeFillHead;
typedef struct ScopeSrcC {
	Relation	rel;
	Oid			btree;
	AttrNumber	a, b;
	SiftKeyMap *km, *kma;
} ScopeSrcC;
extern int	sift_rs_scope_hook_journals(const SiftScopeFillHead *f, int scope);
extern SiftConnStamp sift_rs_scope_hook_stamp(const SiftScopeFillHead *f, int scope, int journal);
extern void sift_rs_b1_cb_void(uint32 id, void *a, void *b, uint32 u0, uint32 u1, uint32 u2);
extern uint64 sift_rs_b1_cb_u64(uint32 id, const void *a, const void *b, int64 i0, uint64 u0, void *c);
extern SiftConnStamp sift_rs_conn_fill_stamp_cb(const SiftColFill *hook, int i);
static bool option_holds(Datum options, const char *name, const char *value) {
	ListCell   *lc;
	foreach(lc, untransformRelOptions(options)) {
		DefElem    *d = lfirst(lc);
		if (strcmp(d->defname, name) == 0)
			return value != NULL && strcmp(defGetString(d), value) == 0;
	}
	return value == NULL;
}
static void write_options(Relation index, List *defs, bool reset, bool validate) {
	Relation	pgclass = table_open(RelationRelationId, RowExclusiveLock);
	HeapTuple	tuple, newtuple;
	ItemPointerData otid;
	Datum		old, newopts, values[Natts_pg_class] = {0};
	bool		isnull, nulls[Natts_pg_class] = {false}, repl[Natts_pg_class] = {false};
	List	   *todo = NIL;
	sift_catalog_write_guard("an index option");
	CommandCounterIncrement();
	tuple = SearchSysCache1(RELOID, ObjectIdGetDatum(RelationGetRelid(index)));
	SIFT_INVARIANT(HeapTupleIsValid(tuple), "sift_col: no pg_class row for index %u", RelationGetRelid(index));
	otid = tuple->t_self;
	LockTuple(pgclass, &otid, InplaceUpdateTupleLock);
	old = SysCacheGetAttr(RELOID, tuple, Anum_pg_class_reloptions, &isnull);
	foreach_node(DefElem, def, defs)
		if (!option_holds(isnull ? (Datum) 0 : old, def->defname, reset ? NULL : defGetString(def)))
			todo = lappend(todo, def);
	if (todo != NIL) {
		newopts = transformRelOptions(isnull ? (Datum) 0 : old, todo, NULL, NULL, false, reset);
		if (validate)
			(void) index_reloptions(index->rd_indam->amoptions, newopts, true);
		values[Anum_pg_class_reloptions - 1] = newopts, nulls[Anum_pg_class_reloptions - 1] = newopts == (Datum) 0, repl[Anum_pg_class_reloptions - 1] = true;
		newtuple = heap_modify_tuple(tuple, RelationGetDescr(pgclass), values, nulls, repl);
		sift_cat_update(pgclass, newtuple), heap_freetuple(newtuple);
	}
	UnlockTuple(pgclass, &otid, InplaceUpdateTupleLock);
	ReleaseSysCache(tuple), table_close(pgclass, RowExclusiveLock);
	if (todo != NIL) {
		CommandCounterIncrement();
		sift_maint_options_written(index);
	}
}
static void r3_ts_start(SortPgBundle *b) {
	MemoryContext old = MemoryContextSwitchTo(b->cx);
	Oid			ops[SIFT_COL_CUT_MAX + 1], coll[SIFT_COL_CUT_MAX + 1] = {InvalidOid};
	bool		nulls[SIFT_COL_CUT_MAX + 1] = {false};
	for (int i = 0; i <= b->nleaf; i++)
		ops[i] = Int8LessOperator;
	b->ts = tuplesort_begin_heap(b->desc, b->nleaf + 1, b->att, ops, coll, nulls, b->work_kb, NULL, TUPLESORT_NONE);
	MemoryContextSwitchTo(old);
}
static uint64 r3_hash_varlena(Datum d) {
	struct varlena *v = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(d));
	return DatumGetUInt64(hash_any_extended((unsigned char *) VARDATA_ANY(v), VARSIZE_ANY_EXHDR(v), 0));
}
static void r3_hook_batch(SiftColFill *h, SiftColBatch *v) { ((SiftScopeFillHead *) h)->conn->batch(((SiftScopeFillHead *) h)->conn, v); }
static SiftConnStamp r3_hook_stamp(const SiftColFill *h, int i) { return ((const SiftScopeFillHead *) h)->conn->stamp(((const SiftScopeFillHead *) h)->conn, i); }
static int r3_hook_scope_journals(const SiftColFill *h, int s) { return sift_rs_scope_hook_journals((const SiftScopeFillHead *) h, s); }
static SiftConnStamp r3_hook_scope_stamp(const SiftColFill *h, int s, int j) { return sift_rs_scope_hook_stamp((const SiftScopeFillHead *) h, s, j); }
static void r3_hook_end(SiftColFill *h) { sift_rs_b1_cb_void(0, h, ((SiftScopeFillHead *) h)->conn, 0, 0, 0); }
static void r3_conn_fill_batch_cb(SiftColFill *h, SiftColBatch *v) { sift_rs_b1_cb_void(1, h, v, 0, 0, 0); }
static void r3_conn_fill_end_cb(SiftColFill *h) { sift_rs_b1_cb_void(2, h, NULL, 0, 0, 0); }
static void r3_lower_dir_fn(SiftMetaPageData *m, SiftDirectoryData *d, Page e pg_attribute_unused(), void *a) { sift_rs_scope_floor_lower_cb(m, d, (const SiftScopeStamps *) a); }
static void r3_put_dir_fn(SiftMetaPageData *m, SiftDirectoryData *d pg_attribute_unused(), Page e pg_attribute_unused(), void *a) { sift_rs_scope_floor_put_cb(m, (const SiftScopeStamps *) a); }
static uint64 r3_unit_spare_oldest(void *x pg_attribute_unused()) { return sift_rs_unit_spare_oldest(); }
static bool r3_unit_spare_evict_one(void *x pg_attribute_unused()) { return sift_rs_unit_spare_evict_one(); }
static const SiftCacheKind r3_unit_spare_kind = {.name = "col_unit_spare", .oldest = r3_unit_spare_oldest, .evict_one = r3_unit_spare_evict_one};
static uint64 r3_dead_oldest(void *x pg_attribute_unused()) { return sift_rs_dead_oldest(); }
static bool r3_dead_evict_one(void *x pg_attribute_unused()) { return sift_rs_dead_evict_one(); }
static void r3_dead_evict_all(void *x pg_attribute_unused()) { sift_rs_dead_evict_all(); }
static const SiftCacheKind r3_dead_kind = {.name = "col_dead_cxt", .oldest = r3_dead_oldest, .evict_one = r3_dead_evict_one, .evict_all = r3_dead_evict_all};
static void r3_unit_view_fill(void *s, uint32 u, uint32 o, uint32 l) { sift_rs_b1_cb_void(3, s, NULL, u, o, l); }
static SiftCDict *r3_dict_load(SiftColSegment *s, int c, MemoryContext mc) { return (SiftCDict *) (uintptr_t) sift_rs_b1_cb_u64(0, s, mc, c, 0, NULL); }
static int64 r3_look_find(const SiftCDictLook *l, const char *s, uint32 n) { return (int64) sift_rs_b1_cb_u64(1, l, s, 0, n, NULL); }
static uint32 r3_look_match(const SiftCDictLook *l, SiftColOp op, const SiftColValue *c, int nv, uint64 *lut) { return (uint32) sift_rs_b1_cb_u64(2, l, c, (int64) op, (uint64) (uint32) nv, lut); }
static uint32 r3_look_match_blocks(const SiftCDictLook *l, SiftColOp op, const SiftColValue *c, int nv, uint64 *lut) { return (uint32) sift_rs_b1_cb_u64(3, l, c, (int64) op, (uint64) (uint32) nv, lut); }
static const char *r3_look_str(const SiftCDictLook *l, uint32 c, uint32 *n) { return (const char *) (uintptr_t) sift_rs_b1_cb_u64(4, l, NULL, 0, c, n); }
static const char *r3_lazy_get(const void *g, uint32 c, uint32 *n, char *b) { return (const char *) (uintptr_t) sift_rs_b1_cb_u64(5, g, b, 0, c, n); }
static bool r3_probe_ok(SiftColSegment *s, GOrdLeaf *g, int c) { return sift_rs_b1_cb_u64(6, s, g, c, 0, NULL) != 0; }
static void *r3_probe_open(SiftColSegment *s, GOrdLeaf *g, int c) { return (void *) (uintptr_t) sift_rs_b1_cb_u64(7, s, g, c, 0, NULL); }
static void r3_probe_close(void *h) { sift_rs_b1_cb_void(4, h, NULL, 0, 0, 0); }
static bool r3_probe_key(void *h, uint64 a, int64 *k) { return sift_rs_b1_cb_u64(8, h, NULL, 0, a, k) != 0; }
void __attribute__((noreturn)) sift_f1b1_seg_corrupt_raise(Relation rel, uint64 gen, const char *msg) {
	SIFT_DAMAGE_INDEX(rel, errmsg("sift index \"%s\" segment %llu is corrupted", RelationGetRelationName(rel), ULL(gen)), errdetail("%s", msg));
	pg_unreachable();
}
static uint64 f1b1_kc_op(uint32 op, CpgCall *c) {
	switch (op) {
	case 1: {
		Relation	index = c->p[0];
		KeycolsRelInfoC *o = c->p[1];
		const SiftColRel *rel = sift_col_rel_private(index, CurrentMemoryContext);
		const SiftColF1Rel *f1 = rel->f1;
		*o = (KeycolsRelInfoC){.schema = rel->schema, .pagg = f1 ? &f1->pagg : NULL, .key_cut = f1 && sift_col_key_cut(rel), .ncut = f1 ? f1->ncut : 0, .indnatts = index->rd_index->indnatts, .indnkeyatts = IndexRelationGetNumberOfKeyAttributes(index)};
		return (f1 ? (void) memcpy(o->cut, f1->cut, Min(f1->ncut, 8) * sizeof(int)) : (void) 0, 0);
	}
	case 2: return c->b[0] ? sift_attr_is_unique(c->p[0], (AttrNumber) c->i[0]) : sift_attr_is_fk(c->p[0], (AttrNumber) c->i[0]);
	case 3: {
		Relation	heap = c->p[0];
		Form_pg_attribute att = TupleDescAttr(RelationGetDescr(heap), (int) c->i[0] - 1);
		HeapTuple	tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(RelationGetRelid(heap)), Int16GetDatum((AttrNumber) c->i[0]), BoolGetDatum(false));
		c->i[4] = att->attlen, c->b[3] = att->attbyval, c->b[1] = c->b[2] = false;
		if (tp != NULL) {
			Form_pg_statistic st = (Form_pg_statistic) GETSTRUCT(tp);
			AttStatsSlot ss;
			c->d[0] = st->stadistinct, c->i[1] = st->stawidth, c->d[1] = st->stanullfrac;
			if (get_attstatsslot(&ss, tp, STATISTIC_KIND_CORRELATION, InvalidOid, ATTSTATSSLOT_NUMBERS)) {
				if (ss.nnumbers > 0) {
					double		v = fabs(ss.numbers[0]);
					c->b[1] = true, memcpy(&c->u[1], &v, sizeof(v));
				}
				free_attstatsslot(&ss);
			}
			if (att->attbyval && get_attstatsslot(&ss, tp, STATISTIC_KIND_HISTOGRAM, InvalidOid, ATTSTATSSLOT_VALUES)) {
				if (ss.nvalues > 1)
					c->b[2] = true, c->i[2] = att->attlen == 2 ? DatumGetInt16(ss.values[0]) : att->attlen == 4 ? DatumGetInt32(ss.values[0]) : DatumGetInt64(ss.values[0]), c->i[3] = att->attlen == 2 ? DatumGetInt16(ss.values[ss.nvalues - 1]) : att->attlen == 4 ? DatumGetInt32(ss.values[ss.nvalues - 1]) : DatumGetInt64(ss.values[ss.nvalues - 1]);
				free_attstatsslot(&ss);
			}
			ReleaseSysCache(tp);
		}
		return tp != NULL;
	}
	case 4: {
		if (c->i[0] == 1)
			return (uint64) (uintptr_t) GetAccessStrategy(BAS_BULKREAD);
		if (c->i[0] == 2)
			return (FreeAccessStrategy(c->p[0]), 0);
		Buffer		buf = ReadBufferExtended(c->p[0], MAIN_FORKNUM, (BlockNumber) c->u[0], RBM_NORMAL, c->p[1]);
		Page		page;
		uint64		rows = 0;
		LockBuffer(buf, BUFFER_LOCK_SHARE);
		page = BufferGetPage(buf);
		if (!PageIsNew(page))
			for (OffsetNumber off = FirstOffsetNumber; off <= PageGetMaxOffsetNumber(page); off++) {
				ItemId		lp = PageGetItemId(page, off);
				if (ItemIdIsNormal(lp) && (((HeapTupleHeader) PageGetItem(page, lp))->t_infomask & HEAP_XMAX_INVALID))
					rows++;
			}
		UnlockReleaseBuffer(buf);
		return rows;
	}
	case 6: {
		Relation	heap = c->p[0];
		BlockNumber pages = 0;
		double		tuples = 0, allvis = 0;
		c->b[0] = heap->rd_rel->reltuples < 0 || heap->rd_rel->relpages == 0;
		if (!c->b[0] || c->b[1])
			table_relation_estimate_size(heap, NULL, &pages, &tuples, &allvis);
		return (c->d[0] = tuples, RelationGetNumberOfBlocks(heap));
	}
	case 7:
		if (c->i[0] == 0) {
			Relation	heap = c->p[0], index = c->p[1];
			bool		ok = c->i[1] != 0 && sift_catalog_write_ok() && !ReindexIsProcessingIndex(RelationGetRelid(index)) && !ReindexIsProcessingHeap(RelationGetRelid(heap)) &&
				!SearchSysCacheExists3(STATRELATTINH, ObjectIdGetDatum(RelationGetRelid(heap)), Int16GetDatum((AttrNumber) c->i[1]), BoolGetDatum(false));
			if (ok)
				c->p[2] = (void *) quote_identifier(sift_namespace_name(RelationGetNamespace(heap))), c->p[3] = (void *) quote_identifier(RelationGetRelationName(heap));
			return ok;
		}
		if (c->i[0] == 1)
			return (uint64) (uintptr_t) quote_identifier(get_attname(RelationGetRelid((Relation) c->p[0]), (AttrNumber) c->i[1], false));
		if (SPI_connect() == SPI_OK_CONNECT) {
			(void) SPI_execute(c->p[0], false, 0);
			SPI_finish();
			CommandCounterIncrement();
		}
		return 0;
	case 8: return (sift_col_set_option(c->p[0], c->p[1], c->p[2]), 0);
	case 9: {
		Relation	idx = c->p[0];
		int64		w = c->i[0];
		return (uint64) (uintptr_t) (w == 0 ? sift_col_options_key_order(idx) : w == 1 ? sift_col_options_key_columns(idx) : w == 2 ? sift_col_options_order_array_columns(idx) : w == 3 ? sift_col_options_point_tid_columns(idx) : w == 4 ? sift_col_options_paths_raw(idx) : w == 5 ? sift_col_options_preagg(idx) : w == 6 ? sift_col_options_rollup_columns(idx) : w == 7 ? sift_col_options_order_array_group(idx) : w == 8 ? sift_col_options_key_cut(idx) : w == 9 ? sift_col_options_row_key(idx) : NULL);
	}
	case 10: return ConditionalLockRelationOid(((Relation) c->p[0])->rd_index->indrelid, ShareUpdateExclusiveLock);
	case 11:
		if (c->i[0] == 0) {
			c->p[0] = table_open(((Relation) c->p[0])->rd_index->indrelid, AccessShareLock), c->b[0] = c->b[0] && !ActiveSnapshotSet();
			if (c->b[0])
				PushActiveSnapshot(GetTransactionSnapshot());
		} else {
			if (c->b[0])
				PopActiveSnapshot();
			table_close(c->p[0], NoLock);
		}
		return 0;
	case 13:
		ereport(NOTICE, (errmsg("sift_col index \"%s\": the rewrite chooses again from the data: %s", RelationGetRelationName((Relation) c->p[0]), (const char *) c->p[1]), errdetail("Rows appended since the build change what the defaults choose; an option you wrote is never changed."), errhint("ALTER INDEX %s SET (point_tid_columns = 'off') keeps a choice off; the other options do the same.", sift_col_index_ref((Relation) c->p[0]))));
		return 0;
	case 14: return (sift_ktab_spec(c->p[0], c->p[1]), 0);
	case 15: return (uint64) (uintptr_t) sift_col_suggest_spec(c->p[0], (AttrNumber) c->i[0], c->p[1], (int) c->i[1], c->p[2], c->p[3], c->p[4]);
	case 16: {
		if (c->i[0] == 0) {
			List	   *l = RelationGetIndexList((Relation) c->p[0]);
			Oid		   *out = c->p[1];
			int			n = 0;
			foreach_oid(oid, l)
				if (n < (int) c->i[1])
					out[n++] = oid;
			return (uint64) n;
		}
		HeapTuple	t = SearchSysCache1(INDEXRELID, ObjectIdGetDatum((Oid) c->u[0]));
		bool		ok = false;
		if (HeapTupleIsValid(t)) {
			Form_pg_index ix = (Form_pg_index) GETSTRUCT(t);
			ok = ix->indisvalid && !ix->indisunique && ix->indnkeyatts >= 2 && get_rel_relam(ix->indexrelid) == BTREE_AM_OID;
			if (ok)
				c->i[1] = ix->indkey.values[0], c->i[2] = ix->indkey.values[1], c->p[0] = get_rel_name(ix->indexrelid);
			ReleaseSysCache(t);
		}
		return ok;
	}
	case 17: return varstr_cmp("a", 1, "B", 1, TupleDescAttr(RelationGetDescr((Relation) c->p[0]), (int) c->i[0] - 1)->attcollation) < 0;
	case 18: {
		Oid			ty = (Oid) c->u[0], elem = sift_col_is_array_type(ty) ? get_element_type(ty) : InvalidOid;
		return (c->b[1] = sift_col_is_array_type(ty), c->b[2] = OidIsValid(elem) && sift_shred_array_elem_ok(elem) && strcmp(quote_identifier((const char *) c->p[0]), (const char *) c->p[0]) == 0, c->b[3] = OidIsValid(elem) ? get_typbyval(elem) : false, elem);
	}
	case 19:
		if (c->i[0] == 0) {
			TableScanDesc sc = table_beginscan_strat(c->p[0], c->p[1] ? (Snapshot) c->p[1] : GetActiveSnapshot(), 0, NULL, true, false);
			heap_setscanlimits(sc, (BlockNumber) c->u[0], (BlockNumber) c->u[1]);
			if (c->b[0])
				c->p[1] = table_slot_create(c->p[0], NULL);
			return (uint64) (uintptr_t) sc;
		}
		if (c->i[0] == 1) {
			CHECK_FOR_INTERRUPTS();
			return table_scan_getnextslot(c->p[0], ForwardScanDirection, c->p[1]);
		}
		if (c->i[0] == 2) {
			if (c->p[1] != NULL)
				ExecDropSingleTupleTableSlot(c->p[1]);
			table_endscan(c->p[0]);
		} else if (c->i[0] == 3)
			return (uint64) (uintptr_t) MakeSingleTupleTableSlot(RelationGetDescr((Relation) c->p[0]), &TTSOpsHeapTuple);
		else if (c->i[0] == 4)
			ExecStoreHeapTuple(((const SiftColSample *) c->p[0])->rows[c->u[0]].tuple, c->p[1], false);
		else if (c->i[0] == 5)
			ExecDropSingleTupleTableSlot(c->p[0]);
		else
			return ((const SiftColSample *) c->p[0])->nrows;
		return 0;
	case 23: {
		bool		isnull;
		Datum		d = slot_getattr(c->p[1], (AttrNumber) c->i[0], &isnull);
		Form_pg_attribute att = TupleDescAttr(RelationGetDescr((Relation) c->p[0]), (int) c->i[0] - 1);
		return isnull ? 1 : ((att->attbyval ? sift_fib64((uint64) DatumGetInt64(d)) : att->attlen == -1 ? r3_hash_varlena(d) : DatumGetUInt64(hash_any_extended((unsigned char *) DatumGetPointer(d), att->attlen, 0))) | 2);
	}
	case 24: {
		bool		isnull;
		Datum		d = slot_getattr(c->p[0], (AttrNumber) c->i[0], &isnull);
		c->b[1] = !isnull;
		if (!isnull) {
			ArrayType  *a = DatumGetArrayTypeP(d);
			ArrayIterator it = array_create_iterator(a, 0, NULL);
			void		(*cb) (void *, uint64) = (void (*)(void *, uint64)) c->p[1];
			Datum		val;
			uint64		nelems = 0;
			c->u[1] = DatumGetUInt64(hash_any_extended((unsigned char *) a, VARSIZE(a), 0));
			while (*(const uint64 *) c->p[3] < c->u[2] && array_iterate(it, &val, &isnull)) {
				nelems++;
				if (!isnull)
					cb(c->p[2], c->b[0] ? sift_fib64((uint64) DatumGetInt64(val)) : r3_hash_varlena(val));
			}
			return (array_free_iterator(it), (c->u[2] = nelems, VARSIZE(a)));
		}
		return 0;
	}
	case 25: return (uint64) sift_limit(cube_groups, SIFT_PAGG_DEF_GROUPS);
	default: return 0;
	}
}
static uint64 f1b1_ord_op(uint32 op, CpgCall *c) {
	switch (op) {
	case 30:
		sift_cbatch_add_from(c->p[0], c->p[1], (uint32) c->u[0]);
		return 0;
	case 31:
		if (c->i[0] == 0)
			return sift_colk_first_unit(c->p[0], c->p[1], c->p[2]);
		if (c->i[0] == 1)
			sift_colk_unit_head(c->p[0], c->p[1], (uint32) c->u[0], c->p[2]);
		else
			return (uint64) (uintptr_t) sift_colk_slice_bounds(c->p[0], c->p[1], (int) c->i[1], &c->u[1]);
		return 0;
	case 32: {
		const SiftColRel *r = sift_col_rel(c->p[0]); /* check-memory: allow no lock or catalog read before last use */
		return (memcpy(c->p[1], r->f1->cut, (Size) r->f1->ncut * sizeof(int)), (uint64) r->f1->ncut);
	}
	case 33: {
		SortPgBundle *b = c->p[0];
		if (c->i[0] == 0) {
			MemoryContext cx = c->p[0];
			int			nl = (int) c->i[1];
			TupleDesc	desc = CreateTemplateTupleDesc(nl + 2);
			b = MemoryContextAllocZero(cx, sizeof(SortPgBundle));
			for (int i = 0; i <= nl; i++)
				TupleDescInitEntry(desc, i + 1, "k", INT8OID, -1, 0);
			TupleDescInitEntry(desc, nl + 2, "row", BYTEAOID, -1, 0), sift_tupdesc_finalize(desc);
			*b = (SortPgBundle){.cx = cx, .nleaf = nl, .work_kb = (int) c->i[2], .desc = desc, .put = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual), .get = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple)};
			for (int i = 0; i <= nl; i++)
				b->att[i] = i + 1;
			return (r3_ts_start(b), (uint64) (uintptr_t) b);
		}
		if (c->i[0] == 1)
			r3_ts_start(b);
		else if (c->i[0] == 2 && b->ts != NULL) {
#ifdef SIFT_TESTING
			if (c->b[0]) {
				TuplesortInstrumentation st;
				tuplesort_get_stats(b->ts, &st);
				if (st.spaceType == SORT_SPACE_TYPE_DISK)
					sift_test_cut_sort_disk_kb += st.spaceUsed;
			}
#endif
			tuplesort_end(b->ts), b->ts = NULL;
		} else if (c->i[0] == 3) {
			const SortKeys *k = c->p[1];
			ExecClearTuple(b->put);
			for (int i = 0; i <= b->nleaf; i++)
				b->put->tts_isnull[i] = k->isnull[i], b->put->tts_values[i] = Int64GetDatum(k->key[i]);
			b->put->tts_isnull[b->nleaf + 1] = false, b->put->tts_values[b->nleaf + 1] = PointerGetDatum(c->p[2]), ExecStoreVirtualTuple(b->put), tuplesort_puttupleslot(b->ts, b->put);
		} else if (c->i[0] == 5) {
			tuplesort_performsort(b->ts);
			if (c->u[0] > 0) {
#ifdef SIFT_TESTING
				TuplesortInstrumentation st;
				tuplesort_get_stats(b->ts, &st);
				sift_test_cut_sort_rows += c->u[0];
				if (st.spaceType == SORT_SPACE_TYPE_DISK) {
					sift_test_cut_sort_disk_kb += st.spaceUsed;
					SIFT_SPILL_GATE(SIFT_TEST_PHASE_COL_SORT_SPILL);
				}
#endif
				elog(DEBUG1, "sift_col merge: %llu rows sorted", (unsigned long long) c->u[0]);
			}
		} else if (c->i[0] == 6) {
			bool		isnull;
			return (b->ts == NULL || !tuplesort_gettupleslot(b->ts, true, false, b->get, NULL)) ? 0 : (uint64) (uintptr_t) VARDATA_ANY(DatumGetByteaPP(slot_getattr(b->get, b->nleaf + 2, &isnull)));
		} else if (c->i[0] == 7) {
			ExecDropSingleTupleTableSlot(b->put), ExecDropSingleTupleTableSlot(b->get);
		}
		return 0;
	}
	case 34:
		SIFT_SPILL_GATE(SIFT_TEST_PHASE_COL_SORT_SPILL);
		elog(DEBUG1, "sift_col merge: %llu rows in %d key ranges", (unsigned long long) c->u[0], (int) c->i[0]);
		return 0;
	case 35: return (uint64) (uintptr_t) sift_mem_allocset_create(c->p[0], c->p[1]);
	case 36: return (uint64) (uintptr_t) sift_rs_own(c->p[0], c->p[1], (void (*)(void *)) c->p[2]);
	case 37: {
		MemoryContext old = MemoryContextSwitchTo(c->p[0]);
		initStringInfo(c->p[1]);
		MemoryContextSwitchTo(old);
		return 0;
	}
	case 38: return (c->i[0] == 0 ? sift_mem_init_sub(c->p[0], c->p[1], c->p[2], false, (Size) c->u[0]) : c->i[0] == 1 ? sift_mem_rebase(c->p[0]) : sift_mem_assert_within(c->p[0]), 0);
	case 39: return (c->i[0] == 0) ? (uint64) (uintptr_t) sift_sw_begin(c->p[0], c->u[0]) : (sift_sw_write_file(c->p[0], c->p[1], c->u[0]), 0);
	case 40:
		if (c->i[0] == 0) {
			BlockNumber f = 0;
			uint32		np = 0;
			sift_live_write(c->p[0], c->u[0], (uint32) c->u[1], c->u[2], &f, &np);
			return (c->u[1] = np, f);
		}
		return sift_wt_write_seghdr(c->p[0], c->p[1], c->p[2], (uint32) c->u[0], c->p[3], (uint32) c->u[1]);
	case 41: return c->i[0] == 0 ? (((SiftColFill *) c->p[0])->batch(c->p[0], c->p[1]), 0) : c->i[0] == 1 ? (*(SiftConnStamp *) c->p[1] = ((const SiftColFill *) c->p[0])->stamp(c->p[0], (int) c->i[1]), 0) : c->i[0] == 2 ? (uint64) (int64) ((const SiftColFill *) c->p[0])->scope_journals(c->p[0], (int) c->i[1]) : c->i[0] == 3 ? (*(SiftConnStamp *) c->p[1] = ((const SiftColFill *) c->p[0])->scope_stamp(c->p[0], (int) c->i[1], (int) c->i[2]), 0) : (((SiftColFirstUnitFn) c->p[0])(c->p[1], c->p[2]), 0);
	default: return 0;
	}
}
static uint64 f1b1_sc_op(uint32 op, CpgCall *c) {
	switch (op) {
	case 60:
		if (c->i[0] == 0 || c->i[0] == 4)
			return (c->b[0] = IsInParallelMode(), (uint64) (uintptr_t) (c->b[0] ? GetActiveSnapshot() : RegisterSnapshot(c->i[0] == 0 ? GetLatestSnapshot() : GetTransactionSnapshot())));
		if (c->i[0] == 1)
			UnregisterSnapshot(c->p[0]);
		else if (c->i[0] == 2) {
			return (c->p[1] = table_slot_create(c->p[1], NULL), (uint64) (uintptr_t) RegisterSnapshot(GetTransactionSnapshot()));
		} else if (c->i[0] == 3) {
			ExecDropSingleTupleTableSlot(c->p[1]), UnregisterSnapshot(c->p[0]);
		} else
			return (uint64) (uintptr_t) (IsInParallelMode() ? GetActiveSnapshot() : GetTransactionSnapshot());
		return 0;
	case 61: {
		Relation	index = c->p[0];
		if (c->i[0] == 0) {
			SiftScopeSpecs *sp;
			return (!sift_col_is_index(index) || (sp = sift_scope_specs(index)) == NULL) ? 0 : (c->i[0] = sp->n, c->p[2] = sp, c->p[3] = (void *) sift_col_rel_private(index, c->p[1]), c->u[1] = index->rd_index->indrelid, 1);
		}
		if (c->i[0] == 1) {
			const SiftScopeSpec *sp = ((SiftScopeSpecs *) c->p[2])->s[c->i[1]];
			ScopeSrcC  *src = c->p[4];
			if (c->i[2] == 0) {
				MemoryContext old;
				const SiftColRel *r = c->p[5];
				src->btree = sift_scope_relation_index(c->p[1], index, sp, &src->rel, &src->a, &src->b);
				old = MemoryContextSwitchTo(c->p[3]);
				src->km = sift_keymap_open(src->rel, src->b, true), src->kma = sift_keymap_transient(src->rel, src->a);
				MemoryContextSwitchTo(old);
				return (c->i[1] = r->first[r->schema->cols[r->scope_leaf[c->i[1]]].attno], sp->joined ? 3 : 1);
			}
			src->btree = sift_scope_hop_index(c->p[1], index, sp, (int) c->i[2], &src->rel, &src->a, &src->b);
		} else if (c->i[0] == 2)
			return (uint64) (int64) sift_scope_take(index, (int) c->i[1], c->p[1], c->p[2]);
		else if (c->i[0] == 3) {
			SiftScopeSpecs *sp = sift_scope_specs(index);
			for (int i = 0; i < sp->n; i++)
				((int *) c->p[1])[i] = sift_scope_njournals(sp->s[i]);
			return (uint64) sp->n;
		} else if (c->i[0] == 4) {
			SiftScopeSpecs *sp;
			return (c->i[0] = (sift_col_is_index(index) && (sp = sift_scope_specs(index)) != NULL) ? sp->n : 0, c->i[0] > 0 ? RelationGetNumberOfBlocks((Relation) c->p[1]) : 0);
		} else if (c->i[0] == 5) {
			AttrNumber	att = get_attnum(RelationGetRelid((Relation) c->p[1]), sift_scope_specs(index)->s[c->i[1]]->fk);
			return (c->i[0] = att, get_atttype(RelationGetRelid((Relation) c->p[1]), att));
		} else {
			const SiftScopeSpec *sp = sift_scope_specs(index)->s[c->i[1]];
			double		sigmas = 0, rows = 0;
			memcpy(&sigmas, &c->u[0], sizeof(sigmas)), memcpy(&rows, &c->u[1], sizeof(rows));
			if (c->d[0] - sigmas * c->d[1] > sp->max_multiplicity) {
				uint64		scaled = (uint64) (rows / ((double) c->i[2] * (uint32) c->u[2]) * (uint32) c->u[3]);
				sift_scope_refuse(sp->key_name, sp->max_multiplicity, (uint64) (c->d[0] * scaled), scaled, true, 0, 0);
			}
		}
		return 0;
	}
	case 62: return c->i[0] == 0 ? (uint64) (uintptr_t) table_open((Oid) c->u[0], AccessShareLock) : c->i[0] == 1 ? (table_close(c->p[0], NoLock), 0) : c->i[0] == 2 ? (uint64) (uintptr_t) index_open((Oid) c->u[0], AccessShareLock) : (index_close(c->p[0], NoLock), 0);
	case 63:
		if (c->i[0] == 0)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("the rows of a batch expand to more than %u scope entries", (uint32) c->u[0]), errdetail("Each row has an entry for every scope key of its member."), errhint("Declare the scope with fewer keys for each member, or build the index on partitions of the table.")));
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift_col index \"%s\" has a scope, which sift.col_format_minor %d cannot write", RelationGetRelationName((Relation) c->p[0]), sift_col_format_minor), errdetail("A scope needs the units cut by key, written at sift.col_format_minor %d or more, and a release before 5.0 cannot read it.", SIFT_COL_FORMAT_PRESENCE), errhint("Build it at the normal setting, or build the index without the scope, which an older library reads.")));
		return 0;
	case 64: return c->i[0] == 0 ? (sift_keymap_collect_begin(c->p[0]), 0) : c->i[0] == 1 ? ((void) sift_keymap_collect_end(c->p[0], false), 0) : c->i[0] == 2 ? (sift_keymap_hold(c->p[0]), 0) : c->i[0] == 3 ? (sift_keymap_release(c->p[0]), 0) : c->i[0] == 4 ? (uint64) sift_keymap_code(c->p[0], (Datum) c->u[0], &c->i[0]) : c->i[0] == 5 ? (sift_keymap_batch_codes(c->p[0], ((const SiftColBatch *) c->p[1])->dict[c->i[1]], ((const SiftColBatch *) c->p[1])->col[c->i[1]].key, ((const SiftColBatch *) c->p[1])->col[c->i[1]].nulls, ((const SiftColBatch *) c->p[1])->nrows, true, c->p[2]), 0) : c->i[0] == 6 ? sift_keymap_typid(c->p[0]) : c->i[0] == 7 ? sift_keymap_collation(c->p[0]) : (uint64) sift_keymap_datum(c->p[0], c->i[1]);
	case 65: return (sift_dir_update(c->p[0], &(SiftDirChange){.fn = c->i[0] == 1 ? r3_lower_dir_fn : r3_put_dir_fn, .arg = c->p[1], .extra = InvalidBuffer}), 0);
	case 66:
		if (c->i[0] == 0) {
			TupleTableSlot *sl = c->p[0];
			bool		nl = false;
			return (c->u[1] = (uint64) slot_getattr(sl, (AttrNumber) c->i[1], &nl), c->b[0] = nl, TupleDescAttr(sl->tts_tupleDescriptor, (int) c->i[1] - 1)->atttypid);
		}
		if (c->i[0] == 1)
			return sift_col_int_datum((Oid) c->u[0], (Datum) c->u[1], &c->i[0]);
		if (c->i[0] == 2) {
			return (!sift_keymap_type((Oid) c->u[0])) ? 0 : (c->i[0] = (int64) sift_member_hash((Oid) c->u[0], (Datum) c->u[1]), 1);
		}
		return (uint64) (int64) ((Oid) c->u[0] == INT2OID ? DatumGetInt16((Datum) c->u[1]) : (Oid) c->u[0] == INT4OID ? DatumGetInt32((Datum) c->u[1]) : DatumGetInt64((Datum) c->u[1]));
	case 67:
		if (c->i[0] == 0)
			sift_ixscan_init(c->p[0], c->p[1], c->p[2], c->p[3], (int) c->i[1], c->p[4], (int) c->i[2]);
		else if (c->i[0] == 1)
			sift_ixscan_rescan(c->p[0], c->p[1]);
		else if (c->i[0] == 2) {
			void	   *sl = sift_ixscan_next_slot(c->p[0]);
			CHECK_FOR_INTERRUPTS();
			return (uint64) (uintptr_t) sl;
		} else if (c->i[0] == 3)
			sift_ixscan_end(c->p[0]);
		else if (c->i[0] == 4)
			return (uint64) (uintptr_t) sift_table_beginscan(c->p[0], c->p[1], 0, NULL);
		else if (c->i[0] == 5) {
			ScanKeyData skey;
			if (!c->b[0])
				ScanKeyEntryInitialize(&skey, 0, (AttrNumber) c->i[1], BTEqualStrategyNumber, InvalidOid, (Oid) c->u[0], (RegProcedure) c->u[1], (Datum) c->u[2]);
			else {
				int16		len;
				bool		byval;
				char		align;
				get_typlenbyvalalign((Oid) c->u[3], &len, &byval, &align), ScanKeyEntryInitialize(&skey, SK_SEARCHARRAY, (AttrNumber) c->i[1], BTEqualStrategyNumber, (Oid) c->u[3], (Oid) c->u[0], (RegProcedure) c->u[1], PointerGetDatum(construct_array(c->p[1], (int) c->i[2], (Oid) c->u[3], len, byval, align)));
			}
			sift_ixscan_rescan(c->p[0], &skey);
		} else {
			Relation	parent = c->p[0], idx = index_open((Oid) c->u[0], AccessShareLock);
			AttrNumber	pos = 0;
			Assert(CheckRelationLockedByMe(parent, AccessShareLock, true));
			for (int j = 0; j < idx->rd_index->indnkeyatts; j++)
				if (idx->rd_index->indkey.values[j] == (AttrNumber) c->i[1])
					pos = j + 1;
			Assert(pos > 0);
			return (index_close(idx, NoLock), (c->i[0] = pos, c->u[1] = RelationGetRelid(parent), TupleDescAttr(RelationGetDescr(parent), (int) c->i[1] - 1)->atttypid));
		}
		return 0;
	case 68: {
		SiftConnPred *pr = c->p[0];
		if (c->i[0] == 0) {
			*pr = (SiftConnPred){0};
			if (OidIsValid((Oid) c->u[0])) {
				Relation	idx = index_open((Oid) c->u[0], AccessShareLock);
				IndexInfo  *ii = BuildIndexInfo(idx);
				if (ii->ii_Predicate != NIL)
					pr->estate = CreateExecutorState(), pr->qual = ExecPrepareQual(ii->ii_Predicate, pr->estate);
				index_close(idx, NoLock);
			}
		} else if (c->i[0] == 1) {
			if (pr->qual == NULL)
				return 1;
			GetPerTupleExprContext(pr->estate)->ecxt_scantuple = c->p[1];
			return ExecQual(pr->qual, GetPerTupleExprContext(pr->estate));
		} else {
			if (pr->estate != NULL)
				FreeExecutorState(pr->estate);
			*pr = (SiftConnPred){0};
		}
		return 0;
	}
	case 69:
		if (c->i[0] == 0) {
			Relation	index = c->p[0];
			const SiftColRel *rel = sift_col_is_index(index) ? sift_col_rel(index) : NULL;
			return (!rel || !rel->f1 || rel->f1->nconn == 0) ? 0 : (c->p[2] = (void *) sift_col_rel_private(index, c->p[1]), c->p[3] = sift_conn_specs(index), c->u[1] = index->rd_index->indrelid, (uint64) ((const SiftColRel *) c->p[2])->f1->nconn);
		}
		if (c->i[0] == 1) {
			Relation	heap = c->p[0], index = c->p[1], parent = NULL;
			const SiftColRel *r = c->p[2];
			const SiftConnSpec *s = ((SiftConnSpecs *) c->p[3])->c[c->i[1]];
			int			a = sift_conn_index_column(index, get_attnum(RelationGetRelid(heap), s->fk));
			Oid			pidx = sift_conn_route_serving(heap, index, s, &parent);
			c->p[4] = parent, c->i[0] = r->f1->conn_found[c->i[1]], c->i[1] = r->first[a];
			if (OidIsValid(pidx))
				c->i[2] = get_attnum(RelationGetRelid(parent), s->parent_key), c->d[0] = sift_conn_rows_of(parent);
			return pidx;
		}
		if (c->i[0] == 2)
			return sift_col_row_key_unique(c->p[0], (AttrNumber) c->i[1]);
		if (c->i[0] == 3)
			sift_cfound_put(c->p[0], (int) c->i[1], &(SiftColValue){.isnull = c->b[0], .tag = SIFT_COLTAG_UNKNOWN, .v.i = 1});
		else if (c->i[0] == 4)
			return sift_conn_keyset_has_one(c->p[0], c->i[1]);
		else if (c->i[0] == 5) {
			Relation	index = c->p[0], parent = NULL;
			Oid			pidx = sift_conn_route_serving(c->p[1], index, ((SiftConnSpecs *) c->p[2])->c[c->i[1]], &parent);
			c->p[3] = parent, c->p[4] = NULL;
			if (OidIsValid(pidx)) {
				Relation	pi = index_open(pidx, AccessShareLock);
				SiftConnStamp now = {0};
				bool		v;
#ifdef SIFT_TESTING
				sift_col_test_inval(index);
#endif
				c->p[4] = pi;
				v = sift_conn_take(parent, pi, c->p[5], &now, NULL) == SIFT_CONN_OK;
				return (c->u[1] = now.lineage, c->u[2] = v ? sift_conn_horizon(pi) : 0, c->d[0] = Max(pi->rd_rel->reltuples, 1), v);
			}
		} else {
#ifdef SIFT_TESTING
			return (sift_col_test_inval(c->p[0]), sift_test_conn_no_horizon);
#endif
		}
		return 0;
	default: return 0;
	}
}
static uint64 f1b1_seg_op(uint32 op, CpgCall *c) {
	switch (op) {
	case 91: {
		SiftColSegment *seg = c->p[0];
		int64		s = c->i[0];
		if (s == 2)
			SIFT_DAMAGE_INDEX(seg->index, errmsg("sift index \"%s\" segment %llu is corrupted", RelationGetRelationName(seg->index), ULL(seg->entry.gen)), errdetail("%s", (const char *) c->p[1]), errhint("A VACUUM of pg_sift 4.2.1 to 4.3.5 could damage the liveness pages of a segment of more than 65,152 superblocks: SELECT * FROM sift.col_repair('%s') restores them, REINDEX rebuilds the index.", RelationGetRelationName(seg->index)));
		else if (s == 3)
			return sift_live_ndead(&PRIV(seg)->live);
		else if (s == 4) {
			PRIV(seg)->live = (SiftLive){seg->index, seg->entry.gen, seg->hdr->live_first, seg->hdr->live_npages, seg->hdr->sb_hi - seg->hdr->sb_lo + 1, seg->hdr->ndocs};
			sift_live_check(&PRIV(seg)->live);
		} else if (s == 5) {
			Buffer		pin = PRIV(seg)->live_pin;
			PRIV(seg)->live_pin = InvalidBuffer;
			if (BufferIsValid(pin))
				ReleaseBuffer(pin);
		} else if (s == 8 && BufferIsValid((Buffer) c->i[1]))
			UnlockReleaseBuffer((Buffer) c->i[1]);
		else if (s == 9)
			sift_live_bits(&PRIV(seg)->live, c->u[0], (uint32) c->u[1], c->p[1], (uint32) c->u[2]);
		else if (s == 10)
			sift_seg_mark_dirty(seg->index, &seg->entry);
		return 0;
	}
	case 92:
		if (c->i[0] == 0)
			return (uint64) (uintptr_t) makeStringInfo();
		if (c->i[0] == 1 || c->i[0] == 2) {
			MemoryContext cx = sift_cache_create_context(c->i[0] == 1 ? "sift cache unit buffers" : "sift cache dead rows");
			sift_cache_register(c->i[0] == 1 ? &r3_unit_spare_kind : &r3_dead_kind);
			return (uint64) (uintptr_t) cx;
		}
		if (c->i[0] == 4)
			return (appendBinaryStringInfo(c->p[0], c->p[1], (int) c->i[1]), 0);
		{
			MemoryContext cx = AllocSetContextCreate(c->p[0], "sift cache dead rows entry", ALLOCSET_SMALL_SIZES);
			return (c->p[1] = MemoryContextAlloc(cx, Max((uint32) c->u[0], 1) * sizeof(SiftKey)), (uint64) (uintptr_t) cx);
		}
	case 93: return (uint64) (uintptr_t) sift_cseg_dict_cached(c->p[0], (int) c->i[1], r3_dict_load);
	case 94:
		if (c->i[0] == 0) {
			Relation	rel = sift_relation_get((Oid) c->u[0]);
			c->p[0] = RelationIsValid(rel) ? rel : NULL;
			if (RelationIsValid(rel)) {
				c->b[0] = rel->rd_rel->relkind == RELKIND_RELATION && rel->rd_rel->relam == HEAP_TABLE_AM_OID, c->i[1] = RelationGetDescr(rel)->natts;
				if (c->i[2] >= 1 && c->i[2] <= c->i[1]) {
					Form_pg_attribute a = TupleDescAttr(RelationGetDescr(rel), (int) c->i[2] - 1);
					c->b[1] = !a->attisdropped, c->u[1] = a->atttypid;
				}
				return RelationGetNumberOfBlocks(rel);
			}
			return 0;
		}
		if (c->i[0] == 1)
			return (RelationClose(c->p[0]), 0);
		{
			Relation	rel = c->p[0];
			OffsetNumber off = (OffsetNumber) c->u[1];
			Buffer		b = ReadBuffer(rel, (BlockNumber) c->u[0]);
			Page		page;
			bool		ok = false;
			LockBuffer(b, BUFFER_LOCK_SHARE);
			page = BufferGetPage(b);
			if (!PageIsNew(page) && !PageIsEmpty(page)) {
				OffsetNumber maxoff = PageGetMaxOffsetNumber(page);
				for (int hop = 0; hop < 2 && off >= FirstOffsetNumber && off <= maxoff; hop++) {
					ItemId		lp = PageGetItemId(page, off);
					if (ItemIdIsRedirected(lp)) {
						off = ItemIdGetRedirect(lp);
						continue;
					}
					if (ItemIdIsNormal(lp) && ItemIdGetLength(lp) >= SizeofHeapTupleHeader) {
						HeapTupleData tup = {.t_data = (HeapTupleHeader) PageGetItem(page, lp), .t_len = ItemIdGetLength(lp)};
						bool		isnull;
						Datum		v = heap_getattr(&tup, (AttrNumber) c->i[1], RelationGetDescr(rel), &isnull);
						if (!isnull) {
							c->i[0] = c->b[0] ? DatumGetInt64(v) : c->b[1] ? (int64) DatumGetInt16(v) : (int64) DatumGetInt32(v);
							ok = true;
						}
					}
					break;
				}
			}
			UnlockReleaseBuffer(b);
			return ok;
		}
	case 96:
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("index \"%s\" has a segment of column format 1.%d, this build reads 1.%d to 1.%d", RelationGetRelationName((Relation) c->p[0]), (int) c->i[1], SIFT_COL_FORMAT_MIN_READ, SIFT_COL_FORMAT_MAX_READ), errhint((int) c->i[1] > SIFT_COL_FORMAT_MAX_READ ? "Use a newer pg_sift, or REINDEX." : "REINDEX; segments of a pre-release column format are not read.")));
		return 0;
	case 97: return (uint64) (uintptr_t) sift_dir_copy(c->p[0]);
	case 98:
		if (c->i[0] == 0)
			((void (*)(void *, SiftKey)) c->p[0])(c->p[1], c->u[0]);
		else if (c->i[0] == 1)
			return ((SiftColFreezeFn) c->p[0])(c->p[1], (uint32) c->u[0], (uint32) c->u[1]);
		else if (c->i[0] == 2) {
			ItemPointerData tid;
			return (sift_key_to_tid(c->u[0], &tid), ((SiftCsegDead) c->p[0])(&tid, c->p[1]));
		} else
			((SiftCsegFoundFn) c->p[0])((uint32) c->u[0], c->p[1], c->p[2], (uint32) c->u[1], c->p[3]);
		return 0;
	default: return 0;
	}
}
SiftStatus sift_f1b1_op(uint32 op, CpgCall *c, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		c->u[0] = op < 30 ? f1b1_kc_op(op, c) : op < 60 ? f1b1_ord_op(op, c) : op < 90 ? f1b1_sc_op(op, c) : f1b1_seg_op(op, c);
	}
	SIFT_HOST_CATCH();
	return st;
}
uint64 sift_f1b1_q(uint32 op, CpgCall *c) {
	switch (op) {
	case 1: return (uint64) (uintptr_t) NameStr(TupleDescAttr(RelationGetDescr((Relation) c->p[0]), (int) c->i[0] - 1)->attname);
	case 2: return (uint64) (int64) (((const SiftColDef *) c->p[1])->path[0] != '\0' ? 0 : ((Relation) c->p[0])->rd_index->indkey.values[((const SiftColDef *) c->p[1])->attno - 1]);
	case 3: return TupleDescAttr(RelationGetDescr((Relation) c->p[0]), (int) c->i[0] - 1)->atttypid;
	case 4: {
		Relation	idx = c->p[0];
		c->b[0] = sift_col_options_key_order_auto(idx), c->b[1] = sift_col_options_key_cut_auto(idx);
		c->b[2] = sift_col_options(idx)->dict_lookup == SIFT_COL_DICT_AUTO;
		return (c->b[3] = sift_col_row_key_on(idx), c->i[0] = sift_col_options(idx)->array_lengths, sift_scope_specs(idx) != NULL);
	}
	case 5: {
		Relation	idx = c->p[0];
		Form_pg_attribute a = TupleDescAttr(RelationGetDescr(idx), (int) c->i[0]);
		return (c->i[0] = idx->rd_index->indkey.values[c->i[0]], c->i[1] = a->attlen, c->b[0] = a->attbyval, c->p[0] = (void *) NameStr(a->attname), c->u[1] = idx->rd_index->indrelid, c->i[2] = idx->rd_index->indnatts, c->i[3] = IndexRelationGetNumberOfKeyAttributes(idx), a->atttypid);
	}
	case 11: return (c->i[1] = ((const SiftColRel *) c->p[0])->scope_leaf[c->i[0]], (uint64) (int64) sift_scope_time_leaf(((const SiftColRel *) c->p[0])->schema->cols, ((const SiftColRel *) c->p[0])->schema->ncols));
	case 12:
		((SiftScopeFillHead *) c->p[0])->hook = (SiftColFill){.batch = r3_hook_batch, .stamp = r3_hook_stamp, .scope_journals = r3_hook_scope_journals, .scope_stamp = r3_hook_scope_stamp, .end = r3_hook_end};
		return 0;
	case 13: return ((Snapshot) c->p[0])->xmin;
	case 15: return (uint64) (uintptr_t) memcpy(c->p[1], &((const SiftMetaPageData *) c->p[0])->scope_floor[c->i[0] * SIFT_SCOPE_JOURNALS], SIFT_SCOPE_JOURNALS * sizeof(SiftConnStamp));
	case 16: {
		SiftMetaPageData *m = c->p[0];
		if (memcmp(&m->scope_floor[c->i[0] * SIFT_SCOPE_JOURNALS], c->p[1], SIFT_SCOPE_JOURNALS * sizeof(SiftConnStamp)) != 0)
			m->scope_paid[c->i[0]] = 0;
		memcpy(&m->scope_floor[c->i[0] * SIFT_SCOPE_JOURNALS], c->p[1], SIFT_SCOPE_JOURNALS * sizeof(SiftConnStamp));
		return 0;
	}
	case 20:
		*(SiftColFill *) c->p[0] = (SiftColFill){.batch = r3_conn_fill_batch_cb, .stamp = sift_rs_conn_fill_stamp_cb, .end = r3_conn_fill_end_cb};
		return 0;
	case 22:
		sift_colk->zone_range(c->p[0], c->p[1], (uint32) c->u[0], c->i[0], c->i[1], c->p[2]);
		return 0;
	case 23:
		sift_colk->zone_notnull(c->p[0], c->p[1], (uint32) c->u[0], c->p[2]);
		return 0;
	case 24:
		sift_colk->zone_set(c->p[0], (uint32) c->u[0], c->p[1], c->p[2]);
		return 0;
	case 26: return (c->u[1] = ((const SiftColSegment *) c->p[0])->index->rd_locator.relNumber, ((const SiftColSegment *) c->p[0])->index->rd_locator.dbOid);
	case 27: {
		const SiftColSegment *seg = c->p[0];
		const SiftColDvUnit *dv = seg->dv ? seg->dv->unit(seg->dv, seg, (uint32) c->u[0]) : NULL;
		return (uint64) (uintptr_t) (dv ? dv->bits : NULL);
	}
	case 28:
		((SiftCUnitView *) c->p[0])->fill = r3_unit_view_fill;
		((SiftCUnitView *) c->p[0])->fill_seg = c->p[1];
		((SiftCUnitView *) c->p[0])->fill_u = (uint32) c->u[0];
		return 0;
	case 31:
		((DictLook *) c->p[0])->look = (SiftCDictLook){c->i[0] <= 1 ? r3_look_find : NULL, c->i[0] == 0 || c->i[0] == 2 ? r3_look_match : c->i[0] == 1 ? r3_look_match_blocks : NULL, r3_look_str};
		return 0;
	case 32:
		*(SiftColDict *) c->p[1] = (SiftColDict){.n = ((DictLook *) c->p[0])->n, .get = r3_lazy_get, .gctx = c->p[0]};
		return 0;
	case 33: return (pg_prng_seed((pg_prng_state *) c->p[0], c->u[0]), 0);
	case 34: return pg_prng_uint64_range((pg_prng_state *) c->p[0], c->u[0], c->u[1]);
	default: return 0;
	}
}
void sift_col_set_option(Relation index, const char *name, const char *value) { write_options(index, list_make1(makeDefElem((char *) name, value ? (Node *) makeString(pstrdup(value)) : NULL, -1)), value == NULL, true); }
void sift_col_set_options(Relation index, List *defs) { write_options(index, defs, false, false); }
void sift_cseg_probe_init(void) {
	sift_gprobe_ok = r3_probe_ok;
	sift_gprobe_open = r3_probe_open;
	sift_gprobe_close = r3_probe_close;
	sift_gprobe_key = r3_probe_key;
}
