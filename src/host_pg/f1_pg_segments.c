/*
 * src/host_pg/f1_pg_segments.c - PostgreSQL leaves and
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
SiftStatus sift_pg_f1_keycols_info(Relation index, KeycolsRelInfoC *o, SiftErrBuf *err) {
	CF_TRY(err, const SiftColRel *rel = sift_col_rel_private(index, CurrentMemoryContext);
	const SiftColF1Rel *f1 = rel->f1;
	*o = (KeycolsRelInfoC){.schema = rel->schema, .pagg = f1 ? &f1->pagg : NULL, .key_cut = f1 && sift_col_key_cut(rel), .ncut = f1 ? f1->ncut : 0, .indnatts = index->rd_index->indnatts, .indnkeyatts = IndexRelationGetNumberOfKeyAttributes(index)};
	if (f1) memcpy(o->cut, f1->cut, Min(f1->ncut, 8) * sizeof(int)));
}
SiftStatus sift_pg_f1_attr_is_unique(bool flag, void *heap, int64 hatt, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = flag ? sift_attr_is_unique(heap, (AttrNumber) hatt) : sift_attr_is_fk(heap, (AttrNumber) hatt)); }
SiftStatus sift_pg_f1_attribute_stats(void *ptr, int64 hatt, uint64 *out_result, int64 *out_num, bool *out_flag, bool *out_flag2, bool *out_flag3, double *out_value, int64 *out_num2, double *out_value2, uint64 *out_value3, int64 *out_num3, int64 *out_num4, SiftErrBuf *err) {
	CF_TRY(err, Relation	heap = ptr;
	Form_pg_attribute att = TupleDescAttr(RelationGetDescr(heap), (int) hatt - 1);
	HeapTuple	tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(RelationGetRelid(heap)), Int16GetDatum((AttrNumber) hatt), BoolGetDatum(false));
	*out_num = att->attlen, *out_flag = att->attbyval, *out_flag2 = *out_flag3 = false;
	if (tp != NULL) {
		Form_pg_statistic st = (Form_pg_statistic) GETSTRUCT(tp);
		AttStatsSlot ss;
		*out_value = st->stadistinct, *out_num2 = st->stawidth, *out_value2 = st->stanullfrac;
		if (get_attstatsslot(&ss, tp, STATISTIC_KIND_CORRELATION, InvalidOid, ATTSTATSSLOT_NUMBERS)) {
			if (ss.nnumbers > 0) {
				double		v = fabs(ss.numbers[0]);
				*out_flag2 = true, memcpy(out_value3, &v, sizeof(v));
			}
			free_attstatsslot(&ss);
		}
		if (att->attbyval && get_attstatsslot(&ss, tp, STATISTIC_KIND_HISTOGRAM, InvalidOid, ATTSTATSSLOT_VALUES)) {
			if (ss.nvalues > 1)
			*out_flag3 = true, *out_num3 = att->attlen == 2 ? DatumGetInt16(ss.values[0]) : att->attlen == 4 ? DatumGetInt32(ss.values[0]) : DatumGetInt64(ss.values[0]), *out_num4 = att->attlen == 2 ? DatumGetInt16(ss.values[ss.nvalues - 1]) : att->attlen == 4 ? DatumGetInt32(ss.values[ss.nvalues - 1]) : DatumGetInt64(ss.values[ss.nvalues - 1]);
			free_attstatsslot(&ss);
		}
		ReleaseSysCache(tp);
	}
	*out_result = tp != NULL);
}
SiftStatus sift_pg_f1_count_page_rows(void *heap, uint64 blkno, void *strat, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, Buffer		buf = ReadBufferExtended(heap, MAIN_FORKNUM, (BlockNumber) blkno, RBM_NORMAL, strat);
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
	*out_result = rows);
}
SiftStatus sift_pg_f1_table_relation_estimate_size(void *ptr, bool flag2, uint64 *out_result, bool *out_flag, double *out_value, SiftErrBuf *err) {
	CF_TRY(err, Relation	heap = ptr;
	BlockNumber pages = 0;
	double		tuples = 0, allvis = 0;
	*out_flag = heap->rd_rel->reltuples < 0 || heap->rd_rel->relpages == 0;
	if (!*out_flag || flag2)
	table_relation_estimate_size(heap, NULL, &pages, &tuples, &allvis);
	*out_result = (*out_value = tuples, RelationGetNumberOfBlocks(heap)));
}
SiftStatus sift_pg_f1_catalog_write_ok(void *ptr, void *ptr2, int64 hatt0, uint64 *out_result, void **out_ptr3, void **out_ptr4, SiftErrBuf *err) {
	CF_TRY(err, Relation	heap = ptr, index = ptr2;
	bool		ok = hatt0 != 0 && sift_catalog_write_ok() && !ReindexIsProcessingIndex(RelationGetRelid(index)) && !ReindexIsProcessingHeap(RelationGetRelid(heap)) &&
	!SearchSysCacheExists3(STATRELATTINH, ObjectIdGetDatum(RelationGetRelid(heap)), Int16GetDatum((AttrNumber) hatt0), BoolGetDatum(false));
	if (ok)
	*out_ptr3 = (void *) quote_identifier(sift_namespace_name(RelationGetNamespace(heap))), *out_ptr4 = (void *) quote_identifier(RelationGetRelationName(heap));
	*out_result = ok);
}
SiftStatus sift_pg_f1_quote_identifier(void *heap, int64 att, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) quote_identifier(get_attname(RelationGetRelid((Relation) heap), (AttrNumber) att, false))); }
SiftStatus sift_pg_f1_spi_connect(void *cs, SiftErrBuf *err) {
	CF_TRY(err, if (SPI_connect() == SPI_OK_CONNECT) {
		(void) SPI_execute(cs, false, 0);
		SPI_finish();
		CommandCounterIncrement();
	});
}
SiftStatus sift_pg_f1_col_set_option(void *ptr, void *name, void *value, SiftErrBuf *err) { CF_TRY(err, sift_col_set_option(ptr, name, value)); }
SiftStatus sift_pg_f1_lock_heap(void *ptr, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = ConditionalLockRelationOid(((Relation) ptr)->rd_index->indrelid, ShareUpdateExclusiveLock)); }
SiftStatus sift_pg_f1_sample_open(void *ptr, bool push_snap, void **out_ptr, bool *out_push_snap, SiftErrBuf *err) {
	CF_TRY(err, *out_ptr = ptr; *out_push_snap = push_snap;
	{
		*out_ptr = table_open(((Relation) *out_ptr)->rd_index->indrelid, AccessShareLock), *out_push_snap = *out_push_snap && !ActiveSnapshotSet();
		if (*out_push_snap)
		PushActiveSnapshot(GetTransactionSnapshot());
	});
}
SiftStatus sift_pg_f1_sample_close(bool pop_snap, void *heap, SiftErrBuf *err) {
	CF_TRY(err, if (pop_snap)
	PopActiveSnapshot();
	table_close(heap, NoLock));
}
SiftStatus sift_pg_f1_keycols_error(void *ptr, void *ptr2, SiftErrBuf *err) { CF_TRY(err, ereport(NOTICE, (errmsg("sift_col index \"%s\": the rewrite chooses again from the data: %s", RelationGetRelationName((Relation) ptr), (const char *) ptr2), errdetail("Rows appended since the build change what the defaults choose; an option you wrote is never changed."), errhint("ALTER INDEX %s SET (point_tid_columns = 'off') keeps a choice off; the other options do the same.", sift_col_index_ref((Relation) ptr))))); }
SiftStatus sift_pg_f1_ktab_spec(void *schema, void *spec, SiftErrBuf *err) { CF_TRY(err, sift_ktab_spec(schema, spec)); }
SiftStatus sift_pg_f1_col_suggest_spec(void *heap, int64 hatt, void *ptr, int64 num, void *ncols, void *ngroups, void *sample, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_col_suggest_spec(heap, (AttrNumber) hatt, ptr, (int) num, ncols, ngroups, sample)); }
SiftStatus sift_pg_f1_relation_get_index_list(void *heap, void *oids, int64 num, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, List	   *l = RelationGetIndexList((Relation) heap);
	Oid		   *out = oids;
	int			n = 0;
	foreach_oid(oid, l)
	if (n < (int) num)
	out[n++] = oid;
	*out_result = (uint64) n);
}
SiftStatus sift_pg_f1_search_sys_cache1(uint64 oid, uint64 *out_result, int64 *out_num, int64 *out_num2, void **out_ptr, SiftErrBuf *err) {
	CF_TRY(err, HeapTuple	t = SearchSysCache1(INDEXRELID, ObjectIdGetDatum((Oid) oid));
	bool		ok = false;
	if (HeapTupleIsValid(t)) {
		Form_pg_index ix = (Form_pg_index) GETSTRUCT(t);
		ok = ix->indisvalid && !ix->indisunique && ix->indnkeyatts >= 2 && get_rel_relam(ix->indexrelid) == BTREE_AM_OID;
		if (ok)
		*out_num = ix->indkey.values[0], *out_num2 = ix->indkey.values[1], *out_ptr = get_rel_name(ix->indexrelid);
		ReleaseSysCache(t);
	}
	*out_result = ok);
}
SiftStatus sift_pg_f1_varstr_cmp(void *ptr, int64 attno, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = varstr_cmp("a", 1, "B", 1, TupleDescAttr(RelationGetDescr((Relation) ptr), (int) attno - 1)->attcollation) < 0); }
SiftStatus sift_pg_f1_col_is_array_type(uint64 value, void *ptr, uint64 *out_result, bool *out_flag, bool *out_flag2, bool *out_flag3, SiftErrBuf *err) {
	CF_TRY(err, Oid			ty = (Oid) value, elem = sift_col_is_array_type(ty) ? get_element_type(ty) : InvalidOid;
	*out_result = (*out_flag = sift_col_is_array_type(ty), *out_flag2 = OidIsValid(elem) && sift_shred_array_elem_ok(elem) && strcmp(quote_identifier((const char *) ptr), (const char *) ptr) == 0, *out_flag3 = OidIsValid(elem) ? get_typbyval(elem) : false, elem));
}
SiftStatus sift_pg_f1_heap_scan_begin(void *heap, void *snap, uint64 start, uint64 len, bool flag, void **out_result, void **out_snap, SiftErrBuf *err) {
	CF_TRY(err, *out_snap = snap;
	TableScanDesc sc = table_beginscan_strat(heap, *out_snap ? (Snapshot) *out_snap : GetActiveSnapshot(), 0, NULL, true, false);
	heap_setscanlimits(sc, (BlockNumber) start, (BlockNumber) len);
	if (flag)
	*out_snap = table_slot_create(heap, NULL);
	*out_result = (void *) sc);
}
SiftStatus sift_pg_f1_heap_scan_next(void *scan, void *slot, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, CHECK_FOR_INTERRUPTS();
	*out_result = table_scan_getnextslot(scan, ForwardScanDirection, slot));
}
SiftStatus sift_pg_f1_heap_scan_end(void *slot, void *scan, SiftErrBuf *err) {
	CF_TRY(err, if (slot != NULL)
	ExecDropSingleTupleTableSlot(slot);
	table_endscan(scan));
}
SiftStatus sift_pg_f1_slot_new(void *heap, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) MakeSingleTupleTableSlot(RelationGetDescr((Relation) heap), &TTSOpsHeapTuple)); }
SiftStatus sift_pg_f1_slot_store(void *sample, uint64 idx, void *slot, SiftErrBuf *err) { CF_TRY(err, ExecStoreHeapTuple(((const SiftColSample *) sample)->rows[idx].tuple, slot, false)); }
SiftStatus sift_pg_f1_slot_drop(void *slot, SiftErrBuf *err) { CF_TRY(err, ExecDropSingleTupleTableSlot(slot)); }
void sift_pg_f1_batch_rows(void *sample, uint64 *out_result) { *out_result = ((const SiftColSample *) sample)->nrows; }
SiftStatus sift_pg_f1_slot_value(void *slot, int64 hatt, void *heap, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, bool		isnull;
	Datum		d = slot_getattr(slot, (AttrNumber) hatt, &isnull);
	Form_pg_attribute att = TupleDescAttr(RelationGetDescr((Relation) heap), (int) hatt - 1);
	*out_result = isnull ? 1 : ((att->attbyval ? sift_fib64((uint64) DatumGetInt64(d)) : att->attlen == -1 ? r3_hash_varlena(d) : DatumGetUInt64(hash_any_extended((unsigned char *) DatumGetPointer(d), att->attlen, 0))) | 2));
}
SiftStatus sift_pg_f1_slot_values(void *slot, int64 num, void *arr_el_add_cb, void *ptr, uint64 value2, void *el_ctx, bool byvals, uint64 *out_result, bool *out_flag, uint64 *out_value, uint64 *out_value2, SiftErrBuf *err) {
	CF_TRY(err, *out_value2 = value2;
	bool		isnull;
	Datum		d = slot_getattr(slot, (AttrNumber) num, &isnull);
	*out_flag = !isnull;
	if (!isnull) {
		ArrayType  *a = DatumGetArrayTypeP(d);
		ArrayIterator it = array_create_iterator(a, 0, NULL);
		void		(*cb) (void *, uint64) = (void (*)(void *, uint64)) arr_el_add_cb;
		Datum		val;
		uint64		nelems = 0;
		*out_value = DatumGetUInt64(hash_any_extended((unsigned char *) a, VARSIZE(a), 0));
		while (*(const uint64 *) ptr < *out_value2 && array_iterate(it, &val, &isnull)) {
			nelems++;
			if (!isnull)
			cb(el_ctx, byvals ? sift_fib64((uint64) DatumGetInt64(val)) : r3_hash_varlena(val));
		}
		{ *out_result = (array_free_iterator(it), (*out_value2 = nelems, VARSIZE(a))); goto done; }
	}
	*out_result = 0;
	done: );
}
void sift_pg_f1_cube_group_limit(uint64 *out_result) { *out_result = (uint64) sift_limit(cube_groups, SIFT_PAGG_DEF_GROUPS); }
SiftStatus sift_pg_f1_cbatch_add_from(void *dst, void *src, uint64 value, SiftErrBuf *err) { CF_TRY(err, sift_cbatch_add_from(dst, src, (uint32) value)); }
SiftStatus sift_pg_f1_colk_first_unit(void *ctx, void *seg, void *lo, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_colk_first_unit(ctx, seg, lo)); }
SiftStatus sift_pg_f1_colk_unit_head(void *ctx, void *seg, uint64 value, void *bk, SiftErrBuf *err) { CF_TRY(err, sift_colk_unit_head(ctx, seg, (uint32) value, bk)); }
SiftStatus sift_pg_f1_colk_slice_bounds(void *ctx, void *seg, int64 nseg, void **out_result, uint64 *out_value, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_colk_slice_bounds(ctx, seg, (int) nseg, out_value)); }
SiftStatus sift_pg_f1_col_rel(void *ptr, void *cut_out, uint64 *out_result, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
		const SiftColRel *r = sift_col_rel(ptr); /* check-memory: allow no lock or catalog read before last use */
		*out_result = (memcpy(cut_out, r->f1->cut, (Size) r->f1->ncut * sizeof(int)), (uint64) r->f1->ncut);
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_sort_create(void *ptr, int64 num, int64 num2, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, SortPgBundle *b = ptr;
	{
		MemoryContext cx = ptr;
		int			nl = (int) num;
		TupleDesc	desc = CreateTemplateTupleDesc(nl + 2);
		b = MemoryContextAllocZero(cx, sizeof(SortPgBundle));
		for (int i = 0; i <= nl; i++)
		TupleDescInitEntry(desc, i + 1, "k", INT8OID, -1, 0);
		TupleDescInitEntry(desc, nl + 2, "row", BYTEAOID, -1, 0), sift_tupdesc_finalize(desc);
		*b = (SortPgBundle){.cx = cx, .nleaf = nl, .work_kb = (int) num2, .desc = desc, .put = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual), .get = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple)};
		for (int i = 0; i <= nl; i++)
		b->att[i] = i + 1;
		{ *out_result = (r3_ts_start(b), (uint64) (uintptr_t) b); goto done; }
	}
	done: );
}
SiftStatus sift_pg_f1_sort_start(void *pg_ts, SiftErrBuf *err) {
	CF_TRY(err, SortPgBundle *b = pg_ts;
	r3_ts_start(b));
}
SiftStatus sift_pg_f1_sort_end(void *pg_ts, bool count_stats, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
		SortPgBundle *b = pg_ts;
		if (b->ts != NULL) {
#ifdef SIFT_TESTING
			if (count_stats) {
				TuplesortInstrumentation st;
				tuplesort_get_stats(b->ts, &st);
				if (st.spaceType == SORT_SPACE_TYPE_DISK)
				sift_test_cut_sort_disk_kb += st.spaceUsed;
			}
#endif
			tuplesort_end(b->ts), b->ts = NULL;
		}
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_sort_put(void *pg_ts, void *ptr, void *ptr2, SiftErrBuf *err) {
	CF_TRY(err, SortPgBundle *b = pg_ts;
	{
		const SortKeys *k = ptr;
		ExecClearTuple(b->put);
		for (int i = 0; i <= b->nleaf; i++)
		b->put->tts_isnull[i] = k->isnull[i], b->put->tts_values[i] = Int64GetDatum(k->key[i]);
		b->put->tts_isnull[b->nleaf + 1] = false, b->put->tts_values[b->nleaf + 1] = PointerGetDatum(ptr2), ExecStoreVirtualTuple(b->put), tuplesort_puttupleslot(b->ts, b->put);
	});
}
SiftStatus sift_pg_f1_sort_perform(void *pg_ts, uint64 value, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
		SortPgBundle *b = pg_ts;
		{
			tuplesort_performsort(b->ts);
			if (value > 0) {
#ifdef SIFT_TESTING
				TuplesortInstrumentation st;
				tuplesort_get_stats(b->ts, &st);
				sift_test_cut_sort_rows += value;
				if (st.spaceType == SORT_SPACE_TYPE_DISK) {
					sift_test_cut_sort_disk_kb += st.spaceUsed;
					SIFT_SPILL_GATE(SIFT_TEST_PHASE_COL_SORT_SPILL);
				}
#endif
				elog(DEBUG1, "sift_col merge: %llu rows sorted", (unsigned long long) value);
			}
		}
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_sort_next(void *pg_ts, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, SortPgBundle *b = pg_ts;
	{
		bool		isnull;
		{ *out_result = (b->ts == NULL || !tuplesort_gettupleslot(b->ts, true, false, b->get, NULL)) ? 0 : (uint64) (uintptr_t) VARDATA_ANY(DatumGetByteaPP(slot_getattr(b->get, b->nleaf + 2, &isnull))); goto done; }
	}
	done: );
}
SiftStatus sift_pg_f1_sort_drop(void *pg_ts, SiftErrBuf *err) {
	CF_TRY(err, SortPgBundle *b = pg_ts;
	{
		ExecDropSingleTupleTableSlot(b->put), ExecDropSingleTupleTableSlot(b->get);
	});
}
SiftStatus sift_pg_f1_spill_gate(uint64 value, int64 nranges, SiftErrBuf *err) {
	CF_TRY(err, SIFT_SPILL_GATE(SIFT_TEST_PHASE_COL_SORT_SPILL);
	elog(DEBUG1, "sift_col merge: %llu rows in %d key ranges", (unsigned long long) value, (int) nranges));
}
SiftStatus sift_pg_f1_mem_allocset_create(void *parent, void *name, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_mem_allocset_create(parent, name)); }
SiftStatus sift_pg_f1_rs_own(void *cx, void *ptr_v, void *drop_fn, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_rs_own(cx, ptr_v, (void (*)(void *)) drop_fn)); }
SiftStatus sift_pg_f1_memory_context_switch_to(void *cx, void *si, SiftErrBuf *err) {
	CF_TRY(err, MemoryContext old = MemoryContextSwitchTo(cx);
	initStringInfo(si);
	MemoryContextSwitchTo(old));
}
SiftStatus sift_pg_f1_mem_init_sub(void *ptr, void *name, void *cx, uint64 budget, SiftErrBuf *err) { CF_TRY(err, sift_mem_init_sub(ptr, name, cx, false, (Size) budget)); }
SiftStatus sift_pg_f1_mem_rebase(void *ptr, SiftErrBuf *err) { CF_TRY(err, sift_mem_rebase(ptr)); }
SiftStatus sift_pg_f1_mem_assert_within(void *ptr, SiftErrBuf *err) { CF_TRY(err, sift_mem_assert_within(ptr)); }
SiftStatus sift_pg_f1_sw_begin(void *wt, uint64 seg_gen, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_sw_begin(wt, seg_gen)); }
SiftStatus sift_pg_f1_sw_write_file(void *sw, void *file, uint64 len, SiftErrBuf *err) { CF_TRY(err, sift_sw_write_file(sw, file, len)); }
SiftStatus sift_pg_f1_live_write(void *wt, uint64 seg_gen, uint64 nsb_span, uint64 rows, uint64 *out_result, uint64 *out_nsb_span, SiftErrBuf *err) {
	CF_TRY(err, *out_nsb_span = nsb_span;
	BlockNumber f = 0;
	uint32		np = 0;
	sift_live_write(wt, seg_gen, (uint32) *out_nsb_span, rows, &f, &np);
	*out_result = (*out_nsb_span = np, f));
}
SiftStatus sift_pg_f1_wt_write_seghdr(void *wt, void *hdr, void *ext, uint64 value, void *extra, uint64 extralen, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_wt_write_seghdr(wt, hdr, ext, (uint32) value, extra, (uint32) extralen)); }
SiftStatus sift_pg_f1_batch(void *fill, void *ptr, SiftErrBuf *err) { CF_TRY(err, ((SiftColFill *) fill)->batch(fill, ptr)); }
SiftStatus sift_pg_f1_stamp(void *ptr, void *fill, int64 idx, void **out_ptr, SiftErrBuf *err) {
	CF_TRY(err, *out_ptr = ptr;
	*(SiftConnStamp *) *out_ptr = ((const SiftColFill *) fill)->stamp(fill, (int) idx));
}
SiftStatus sift_pg_f1_scope_journals(void *fill, int64 scope, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) (int64) ((const SiftColFill *) fill)->scope_journals(fill, (int) scope)); }
SiftStatus sift_pg_f1_scope_stamp(void *ptr, void *fill, int64 scope, int64 journal, void **out_ptr, SiftErrBuf *err) {
	CF_TRY(err, *out_ptr = ptr;
	*(SiftConnStamp *) *out_ptr = ((const SiftColFill *) fill)->scope_stamp(fill, (int) scope, (int) journal));
}
SiftStatus sift_pg_f1_first_unit_cb(void *ptr, void *arg, void *batch, SiftErrBuf *err) { CF_TRY(err, ((SiftColFirstUnitFn) ptr)(arg, batch)); }
SiftStatus sift_pg_f1_latest_snapshot(uint64 *out_result, bool *out_flag, SiftErrBuf *err) { CF_TRY(err, *out_result = (*out_flag = IsInParallelMode(), (uint64) (uintptr_t) (*out_flag ? GetActiveSnapshot() : RegisterSnapshot(GetLatestSnapshot())))); }
SiftStatus sift_pg_f1_unregister_snapshot(void *src, SiftErrBuf *err) { CF_TRY(err, UnregisterSnapshot(src)); }
SiftStatus sift_pg_f1_snapshot_slot_create(void *rel, uint64 *out_result, void **out_rel, SiftErrBuf *err) {
	CF_TRY(err, *out_rel = rel;
	*out_result = (*out_rel = table_slot_create(*out_rel, NULL), (uint64) (uintptr_t) RegisterSnapshot(GetTransactionSnapshot())));
}
SiftStatus sift_pg_f1_snapshot_slot_drop(void *slot, void *tmp_snap, SiftErrBuf *err) {
	CF_TRY(err, ExecDropSingleTupleTableSlot(slot), UnregisterSnapshot(tmp_snap));
}
SiftStatus sift_pg_f1_register_transaction_snapshot(void **out_result, bool *out_flag, SiftErrBuf *err) { CF_TRY(err, *out_result = (*out_flag = IsInParallelMode(), (*out_flag ? GetActiveSnapshot() : RegisterSnapshot(GetTransactionSnapshot())))); }
SiftStatus sift_pg_f1_transaction_snapshot(void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) (IsInParallelMode() ? GetActiveSnapshot() : GetTransactionSnapshot())); }
SiftStatus sift_pg_f1_scope_info(void *ptr, void *mcxt, uint64 *out_result, int64 *out_num, void **out_ptr2, void **out_ptr3, uint64 *out_value, SiftErrBuf *err) {
	CF_TRY(err, Relation	index = ptr;
	{
		SiftScopeSpecs *sp;
		{ *out_result = (!sift_col_is_index(index) || (sp = sift_scope_specs(index)) == NULL) ? 0 : (*out_num = sp->n, *out_ptr2 = sp, *out_ptr3 = (void *) sift_col_rel_private(index, mcxt), *out_value = index->rd_index->indrelid, 1); goto done; }
	}
	done: );
}
SiftStatus sift_pg_f1_scope_relation(void *ptr, void *specs, int64 num, void *src0, int64 num2, void *rel_p, void *heap, void *mcxt, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, *out_num = num;
	Relation	index = ptr;
	{
		const SiftScopeSpec *sp = ((SiftScopeSpecs *) specs)->s[*out_num];
		ScopeSrcC  *src = src0;
		if (num2 == 0) {
			MemoryContext old;
			const SiftColRel *r = rel_p;
			src->btree = sift_scope_relation_index(heap, index, sp, &src->rel, &src->a, &src->b);
			old = MemoryContextSwitchTo(mcxt);
			src->km = sift_keymap_open(src->rel, src->b, true), src->kma = sift_keymap_transient(src->rel, src->a);
			MemoryContextSwitchTo(old);
			{ *out_result = (*out_num = r->first[r->schema->cols[r->scope_leaf[*out_num]].attno], sp->joined ? 3 : 1); goto done; }
		}
		src->btree = sift_scope_hop_index(heap, index, sp, (int) num2, &src->rel, &src->a, &src->b);
	}
	*out_result = 0;
	done: );
}
SiftStatus sift_pg_f1_scope_take(void *ptr, int64 num, void *snap, void *stamp0, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, Relation	index = ptr;
	*out_result = (uint64) (int64) sift_scope_take(index, (int) num, snap, stamp0));
}
SiftStatus sift_pg_f1_scope_config(void *ptr, void *nj_out, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, Relation	index = ptr;
	{
		SiftScopeSpecs *sp = sift_scope_specs(index);
		for (int i = 0; i < sp->n; i++)
		((int *) nj_out)[i] = sift_scope_njournals(sp->s[i]);
		{ *out_result = (uint64) sp->n; goto done; }
	}
	done: );
}
SiftStatus sift_pg_f1_scope_count(void *ptr, void *heap, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, Relation	index = ptr;
	{
		SiftScopeSpecs *sp;
		{ *out_result = (*out_num = (sift_col_is_index(index) && (sp = sift_scope_specs(index)) != NULL) ? sp->n : 0, RelationGetNumberOfBlocks((Relation) heap)); goto done; }
	}
	done: );
}
SiftStatus sift_pg_f1_scope_attribute(void *ptr, void *heap, int64 scope, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, Relation	index = ptr;
	{
		AttrNumber	att = get_attnum(RelationGetRelid((Relation) heap), sift_scope_specs(index)->s[scope]->fk);
		{ *out_result = (*out_num = att, get_atttype(RelationGetRelid((Relation) heap), att)); goto done; }
	}
	done: );
}
SiftStatus sift_pg_f1_scope_journal(void *ptr, int64 scope, uint64 value, uint64 value2, double ratio, double se, int64 num, uint64 run_blocks, uint64 nblocks, uint64 *out_value, uint64 *out_value2, SiftErrBuf *err) {
	CF_TRY(err, *out_value = value; *out_value2 = value2;
	Relation	index = ptr;
	{
		const SiftScopeSpec *sp = sift_scope_specs(index)->s[scope];
		double		sigmas = 0, rows = 0;
		memcpy(&sigmas, out_value, sizeof(sigmas)), memcpy(&rows, out_value2, sizeof(rows));
		if (ratio - sigmas * se > sp->max_multiplicity) {
			uint64		scaled = (uint64) (rows / ((double) num * (uint32) run_blocks) * (uint32) nblocks);
			sift_scope_refuse(sp->key_name, sp->max_multiplicity, (uint64) (ratio * scaled), scaled, true, 0, 0);
		}
	});
}
SiftStatus sift_pg_f1_table_open(uint64 relid, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) table_open((Oid) relid, AccessShareLock)); }
SiftStatus sift_pg_f1_table_close(void *heap, SiftErrBuf *err) { CF_TRY(err, table_close(heap, NoLock)); }
SiftStatus sift_pg_f1_index_open(uint64 pred_index, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) index_open((Oid) pred_index, AccessShareLock)); }
SiftStatus sift_pg_f1_index_close(void *idx, SiftErrBuf *err) { CF_TRY(err, index_close(idx, NoLock)); }
SiftStatus sift_pg_f1_scope_limit_error(uint64 max_entries, void *ptr, SiftErrBuf *err) {
	CF_TRY(err, ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("the rows of a batch expand to more than %u scope entries", (uint32) max_entries), errdetail("Each row has an entry for every scope key of its member."), errhint("Declare the scope with fewer keys for each member, or build the index on partitions of the table.")));
	ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift_col index \"%s\" has a scope, which sift.col_format_minor %d cannot write", RelationGetRelationName((Relation) ptr), sift_col_format_minor), errdetail("A scope needs the units cut by key, written at sift.col_format_minor %d or more, and a release before 5.0 cannot read it.", SIFT_COL_FORMAT_PRESENCE), errhint("Build it at the normal setting, or build the index without the scope, which an older library reads."))));
}
SiftStatus sift_pg_f1_scope_index_error(void *ptr, SiftErrBuf *err) { CF_TRY(err, ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift_col index \"%s\" has a scope, which sift.col_format_minor %d cannot write", RelationGetRelationName((Relation) ptr), sift_col_format_minor), errdetail("A scope needs the units cut by key, written at sift.col_format_minor %d or more, and a release before 5.0 cannot read it.", SIFT_COL_FORMAT_PRESENCE), errhint("Build it at the normal setting, or build the index without the scope, which an older library reads.")))); }
SiftStatus sift_pg_f1_keymap_collect_begin(void *ptr, SiftErrBuf *err) { CF_TRY(err, sift_keymap_collect_begin(ptr)); }
SiftStatus sift_pg_f1_keymap_collect_end(void *ptr, SiftErrBuf *err) { CF_TRY(err, (void) sift_keymap_collect_end(ptr, false)); }
SiftStatus sift_pg_f1_keymap_hold(void *km, SiftErrBuf *err) { CF_TRY(err, sift_keymap_hold(km)); }
SiftStatus sift_pg_f1_keymap_release(void *km, SiftErrBuf *err) { CF_TRY(err, sift_keymap_release(km)); }
SiftStatus sift_pg_f1_keymap_code(void *km, uint64 datum, uint64 *out_result, int64 *out_num, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) sift_keymap_code(km, (Datum) datum, out_num)); }
SiftStatus sift_pg_f1_keymap_batch_codes(void *kma, void *ptr, int64 fk_leaf, void *ptr2, SiftErrBuf *err) { CF_TRY(err, sift_keymap_batch_codes(kma, ((const SiftColBatch *) ptr)->dict[fk_leaf], ((const SiftColBatch *) ptr)->col[fk_leaf].key, ((const SiftColBatch *) ptr)->col[fk_leaf].nulls, ((const SiftColBatch *) ptr)->nrows, true, ptr2)); }
void sift_pg_f1_keymap_typid(void *km, uint64 *out_result) { *out_result = sift_keymap_typid(km); }
void sift_pg_f1_keymap_collation(void *pr, uint64 *out_result) { *out_result = sift_keymap_collation(pr); }
SiftStatus sift_pg_f1_keymap_datum(void *ptr, int64 num, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) sift_keymap_datum(ptr, num)); }
SiftStatus sift_pg_f1_lower_directory(void *ptr, void *mine, SiftErrBuf *err) { CF_TRY(err, sift_dir_update(ptr, &(SiftDirChange){.fn = r3_lower_dir_fn, .arg = mine, .extra = InvalidBuffer})); }
SiftStatus sift_pg_f1_put_directory(void *ptr, void *fs, SiftErrBuf *err) { CF_TRY(err, sift_dir_update(ptr, &(SiftDirChange){.fn = r3_put_dir_fn, .arg = fs, .extra = InvalidBuffer})); }
SiftStatus sift_pg_f1_slot_getattr(void *slot, int64 att, uint64 *out_result, uint64 *out_value, bool *out_flag, SiftErrBuf *err) {
	CF_TRY(err, TupleTableSlot *sl = slot;
	bool		nl = false;
	*out_result = (*out_value = (uint64) slot_getattr(sl, (AttrNumber) att, &nl), *out_flag = nl, TupleDescAttr(sl->tts_tupleDescriptor, (int) att - 1)->atttypid));
}
SiftStatus sift_pg_f1_col_int_datum(uint64 typid, uint64 datum, uint64 *out_result, int64 *out_num, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_col_int_datum((Oid) typid, (Datum) datum, out_num)); }
SiftStatus sift_pg_f1_keymap_type(uint64 typid, uint64 datum, uint64 *out_result, int64 *out_num, SiftErrBuf *err) { CF_TRY(err, *out_result = (!sift_keymap_type((Oid) typid)) ? 0 : (*out_num = (int64) sift_member_hash((Oid) typid, (Datum) datum), 1)); }
void sift_pg_f1_datum_get_int16(uint64 ty, uint64 datum, uint64 *out_result) { *out_result = (uint64) (int64) ((Oid) ty == INT2OID ? DatumGetInt16((Datum) datum) : (Oid) ty == INT4OID ? DatumGetInt32((Datum) datum) : DatumGetInt64((Datum) datum)); }
SiftStatus sift_pg_f1_ixscan_init(void *ix, void *rel, void *idx, void *snap, int64 num, void *atts, int64 natts, SiftErrBuf *err) { CF_TRY(err, sift_ixscan_init(ix, rel, idx, snap, (int) num, atts, (int) natts)); }
SiftStatus sift_pg_f1_ixscan_rescan(void *ix, void *ptr, SiftErrBuf *err) { CF_TRY(err, sift_ixscan_rescan(ix, ptr)); }
SiftStatus sift_pg_f1_ixscan_next_slot(void *ix, void **out_result, SiftErrBuf *err) {
	CF_TRY(err, void	   *sl = sift_ixscan_next_slot(ix);
	CHECK_FOR_INTERRUPTS();
	*out_result = (void *) sl);
}
SiftStatus sift_pg_f1_ixscan_end(void *ix, SiftErrBuf *err) { CF_TRY(err, sift_ixscan_end(ix)); }
SiftStatus sift_pg_f1_table_beginscan(void *rel, void *snap, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_table_beginscan(rel, snap, 0, NULL)); }
SiftStatus sift_pg_f1_scan_key_entry_initialize(bool flag, int64 pr, uint64 collation, uint64 eq, uint64 value, uint64 value2, void *ptr, int64 num, void *ix, SiftErrBuf *err) {
	CF_TRY(err, ScanKeyData skey;
	if (!flag)
	ScanKeyEntryInitialize(&skey, 0, (AttrNumber) pr, BTEqualStrategyNumber, InvalidOid, (Oid) collation, (RegProcedure) eq, (Datum) value);
	else {
		int16		len;
		bool		byval;
		char		align;
		get_typlenbyvalalign((Oid) value2, &len, &byval, &align), ScanKeyEntryInitialize(&skey, SK_SEARCHARRAY, (AttrNumber) pr, BTEqualStrategyNumber, (Oid) value2, (Oid) collation, (RegProcedure) eq, PointerGetDatum(construct_array(ptr, (int) num, (Oid) value2, len, byval, align)));
	}
	sift_ixscan_rescan(ix, &skey));
}
SiftStatus sift_pg_f1_seg_index_open(void *ptr, uint64 btree, int64 key, uint64 *out_result, int64 *out_num, uint64 *out_value, SiftErrBuf *err) {
	CF_TRY(err, Relation	parent = ptr, idx = index_open((Oid) btree, AccessShareLock);
	AttrNumber	pos = 0;
	Assert(CheckRelationLockedByMe(parent, AccessShareLock, true));
	for (int j = 0; j < idx->rd_index->indnkeyatts; j++)
	if (idx->rd_index->indkey.values[j] == (AttrNumber) key)
	pos = j + 1;
	Assert(pos > 0);
	*out_result = (index_close(idx, NoLock), (*out_num = pos, *out_value = RelationGetRelid(parent), TupleDescAttr(RelationGetDescr(parent), (int) key - 1)->atttypid)));
}
SiftStatus sift_pg_f1_expression_index_open(void *ptr, uint64 btree, SiftErrBuf *err) {
	CF_TRY(err, SiftConnPred *pr = ptr;
	{
		*pr = (SiftConnPred){0};
		if (OidIsValid((Oid) btree)) {
			Relation	idx = index_open((Oid) btree, AccessShareLock);
			IndexInfo  *ii = BuildIndexInfo(idx);
			if (ii->ii_Predicate != NIL)
			pr->estate = CreateExecutorState(), pr->qual = ExecPrepareQual(ii->ii_Predicate, pr->estate);
			index_close(idx, NoLock);
		}
	});
}
SiftStatus sift_pg_f1_get_per_tuple_expr_context(void *ptr, void *slot, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, SiftConnPred *pr = ptr;
	{
		if (pr->qual == NULL)
		{ *out_result = 1; goto done; }
		GetPerTupleExprContext(pr->estate)->ecxt_scantuple = slot;
		{ *out_result = ExecQual(pr->qual, GetPerTupleExprContext(pr->estate)); goto done; }
	}
	done: );
}
SiftStatus sift_pg_f1_free_executor_state(void *ptr, SiftErrBuf *err) {
	CF_TRY(err, SiftConnPred *pr = ptr;
	{
		if (pr->estate != NULL)
		FreeExecutorState(pr->estate);
		*pr = (SiftConnPred){0};
	});
}
SiftStatus sift_pg_f1_col_is_index(void *ptr, void *mcxt, uint64 *out_result, void **out_ptr2, void **out_ptr3, uint64 *out_value, SiftErrBuf *err) {
	CF_TRY(err, Relation	index = ptr;
	const SiftColRel *rel = sift_col_is_index(index) ? sift_col_rel(index) : NULL;
	*out_result = (!rel || !rel->f1 || rel->f1->nconn == 0) ? 0 : (*out_ptr2 = (void *) sift_col_rel_private(index, mcxt), *out_ptr3 = sift_conn_specs(index), *out_value = index->rd_index->indrelid, (uint64) ((const SiftColRel *) *out_ptr2)->f1->nconn));
}
SiftStatus sift_pg_f1_conn_index_column(void *ptr, void *ptr2, void *rel_p, void *specs, int64 num, uint64 *out_result, void **out_ptr3, int64 *out_num2, int64 *out_num, int64 *out_num3, double *out_value, SiftErrBuf *err) {
	CF_TRY(err, *out_num = num;
	Relation	heap = ptr, index = ptr2, parent = NULL;
	const SiftColRel *r = rel_p;
	const SiftConnSpec *s = ((SiftConnSpecs *) specs)->c[*out_num];
	int			a = sift_conn_index_column(index, get_attnum(RelationGetRelid(heap), s->fk));
	Oid			pidx = sift_conn_route_serving(heap, index, s, &parent);
	*out_ptr3 = parent, *out_num2 = r->f1->conn_found[*out_num], *out_num = r->first[a];
	if (OidIsValid(pidx))
	*out_num3 = get_attnum(RelationGetRelid(parent), s->parent_key), *out_value = sift_conn_rows_of(parent);
	*out_result = pidx);
}
SiftStatus sift_pg_f1_col_row_key_unique(void *parent, int64 key, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_col_row_key_unique(parent, (AttrNumber) key)); }
SiftStatus sift_pg_f1_cfound_put(void *view, int64 fc, bool flag, SiftErrBuf *err) { CF_TRY(err, sift_cfound_put(view, (int) fc, &(SiftColValue){.isnull = flag, .tag = SIFT_COLTAG_UNKNOWN, .v.i = 1})); }
SiftStatus sift_pg_f1_conn_keyset_has_one(void *fc, int64 num, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_conn_keyset_has_one(fc, num)); }
SiftStatus sift_pg_f1_conn_route_serving(void *ptr, void *heap, void *specs, int64 num, void *snap, uint64 *out_result, void **out_ptr2, void **out_ptr3, uint64 *out_value, uint64 *out_value2, double *out_value3, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
		{
			Relation	index = ptr, parent = NULL;
			Oid			pidx = sift_conn_route_serving(heap, index, ((SiftConnSpecs *) specs)->c[num], &parent);
			*out_ptr2 = parent, *out_ptr3 = NULL;
			if (OidIsValid(pidx)) {
				Relation	pi = index_open(pidx, AccessShareLock);
				SiftConnStamp now = {0};
				bool		v;
#ifdef SIFT_TESTING
				sift_col_test_inval(index);
#endif
				*out_ptr3 = pi;
				v = sift_conn_take(parent, pi, snap, &now, NULL) == SIFT_CONN_OK;
				{ *out_result = (*out_value = now.lineage, *out_value2 = v ? sift_conn_horizon(pi) : 0, *out_value3 = Max(pi->rd_rel->reltuples, 1), v); goto done; }
			}
		}
		*out_result = 0;
		done: ;
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_col_test_inval(void *ptr, uint64 *out_result, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
#ifdef SIFT_TESTING
		sift_col_test_inval(ptr);
		*out_result = sift_test_conn_no_horizon;
#else
		*out_result = 0;
#endif
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_damage_index(void *ptr, void *detail, SiftErrBuf *err) {
	CF_TRY(err, SiftColSegment *seg = ptr;
	SIFT_DAMAGE_INDEX(seg->index, errmsg("sift index \"%s\" segment %llu is corrupted", RelationGetRelationName(seg->index), ULL(seg->entry.gen)), errdetail("%s", (const char *) detail), errhint("A VACUUM of pg_sift 4.2.1 to 4.3.5 could damage the liveness pages of a segment of more than 65,152 superblocks: SELECT * FROM sift.col_repair('%s') restores them, REINDEX rebuilds the index.", RelationGetRelationName(seg->index))));
}
SiftStatus sift_pg_f1_live_ndead(void *ptr, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, SiftColSegment *seg = ptr;
	*out_result = sift_live_ndead(&PRIV(seg)->live));
}
SiftStatus sift_pg_f1_live_check(void *ptr, SiftErrBuf *err) {
	CF_TRY(err, SiftColSegment *seg = ptr;
	{
		PRIV(seg)->live = (SiftLive){seg->index, seg->entry.gen, seg->hdr->live_first, seg->hdr->live_npages, seg->hdr->sb_hi - seg->hdr->sb_lo + 1, seg->hdr->ndocs};
		sift_live_check(&PRIV(seg)->live);
	});
}
SiftStatus sift_pg_f1_release_buffer(void *ptr, SiftErrBuf *err) {
	CF_TRY(err, SiftColSegment *seg = ptr;
	{
		Buffer		pin = PRIV(seg)->live_pin;
		PRIV(seg)->live_pin = InvalidBuffer;
		if (BufferIsValid(pin))
		ReleaseBuffer(pin);
	});
}
SiftStatus sift_pg_f1_unlock_release_buffer(int64 buf, SiftErrBuf *err) {
	CF_TRY(err, if (BufferIsValid((Buffer) buf))
	UnlockReleaseBuffer((Buffer) buf));
}
SiftStatus sift_pg_f1_live_bits(void *ptr, uint64 rank_base, uint64 nrows, void *bits, uint64 nw, SiftErrBuf *err) {
	CF_TRY(err, SiftColSegment *seg = ptr;
	sift_live_bits(&PRIV(seg)->live, rank_base, (uint32) nrows, bits, (uint32) nw));
}
SiftStatus sift_pg_f1_seg_mark_dirty(void *ptr, SiftErrBuf *err) {
	CF_TRY(err, SiftColSegment *seg = ptr;
	sift_seg_mark_dirty(seg->index, &seg->entry));
}
SiftStatus sift_pg_f1_make_string_info(void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) makeStringInfo()); }
SiftStatus sift_pg_f1_unit_cache_create(void **out_result, SiftErrBuf *err) {
	CF_TRY(err, MemoryContext cx = sift_cache_create_context("sift cache unit buffers");
	sift_cache_register(&r3_unit_spare_kind);
	*out_result = (void *) cx);
}
SiftStatus sift_pg_f1_dead_cache_create(void **out_result, SiftErrBuf *err) {
	CF_TRY(err, MemoryContext cx = sift_cache_create_context("sift cache dead rows");
	sift_cache_register(&r3_dead_kind);
	*out_result = (void *) cx);
}
SiftStatus sift_pg_f1_dead_entry_create(void *parent, uint64 value, uint64 *out_result, void **out_ptr, SiftErrBuf *err) {
	CF_TRY(err, MemoryContext cx = AllocSetContextCreate(parent, "sift cache dead rows entry", ALLOCSET_SMALL_SIZES);
	*out_result = (*out_ptr = MemoryContextAlloc(cx, Max((uint32) value, 1) * sizeof(SiftKey)), (uint64) (uintptr_t) cx));
}
SiftStatus sift_pg_f1_cseg_dict_cached(void *seg, int64 col, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_cseg_dict_cached(seg, (int) col, r3_dict_load)); }
SiftStatus sift_pg_f1_relation_get(uint64 hrel, int64 hatt, uint64 *out_result, void **out_ptr, bool *out_flag, int64 *out_num, bool *out_flag2, uint64 *out_value, SiftErrBuf *err) {
	CF_TRY(err, Relation	rel = sift_relation_get((Oid) hrel);
	*out_ptr = RelationIsValid(rel) ? rel : NULL;
	if (RelationIsValid(rel)) {
		*out_flag = rel->rd_rel->relkind == RELKIND_RELATION && rel->rd_rel->relam == HEAP_TABLE_AM_OID, *out_num = RelationGetDescr(rel)->natts;
		if (hatt >= 1 && hatt <= *out_num) {
			Form_pg_attribute a = TupleDescAttr(RelationGetDescr(rel), (int) hatt - 1);
			*out_flag2 = !a->attisdropped, *out_value = a->atttypid;
		}
		{ *out_result = RelationGetNumberOfBlocks(rel); goto done; }
	}
	*out_result = 0;
	done: );
}
SiftStatus sift_pg_f1_relation_close(void *rel, SiftErrBuf *err) { CF_TRY(err, RelationClose(rel)); }
SiftStatus sift_pg_f1_read_buffer(void *ptr, uint64 value, uint64 blk, int64 att, bool wide, bool two, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, Relation	rel = ptr;
	OffsetNumber off = (OffsetNumber) value;
	Buffer		b = ReadBuffer(rel, (BlockNumber) blk);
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
				Datum		v = heap_getattr(&tup, (AttrNumber) att, RelationGetDescr(rel), &isnull);
				if (!isnull) {
					*out_num = wide ? DatumGetInt64(v) : two ? (int64) DatumGetInt16(v) : (int64) DatumGetInt32(v);
					ok = true;
				}
			}
			break;
		}
	}
	UnlockReleaseBuffer(b);
	*out_result = ok);
}
SiftStatus sift_pg_f1_segment_error(void *ptr, int64 fmt, SiftErrBuf *err) { CF_TRY(err, ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("index \"%s\" has a segment of column format 1.%d, this build reads 1.%d to 1.%d", RelationGetRelationName((Relation) ptr), (int) fmt, SIFT_COL_FORMAT_MIN_READ, SIFT_COL_FORMAT_MAX_READ), errhint((int) fmt > SIFT_COL_FORMAT_MAX_READ ? "Use a newer pg_sift, or REINDEX." : "REINDEX; segments of a pre-release column format are not read.")))); }
SiftStatus sift_pg_f1_dir_copy(void *dir, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_dir_copy(dir)); }
SiftStatus sift_pg_f1_call_tid_cb(void *fn_ptr, void *arg, uint64 tid, SiftErrBuf *err) { CF_TRY(err, ((void (*)(void *, SiftKey)) fn_ptr)(arg, tid)); }
SiftStatus sift_pg_f1_call_freeze_cb(void *fn_ptr, void *arg, uint64 xmin, uint64 cmin, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = ((SiftColFreezeFn) fn_ptr)(arg, (uint32) xmin, (uint32) cmin)); }
SiftStatus sift_pg_f1_key_to_tid(uint64 key, void *fn_ptr, void *arg, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, ItemPointerData tid;
	*out_result = (sift_key_to_tid(key, &tid), ((SiftCsegDead) fn_ptr)(&tid, arg)));
}
SiftStatus sift_pg_f1_call_found_cb(void *fn_ptr, uint64 value, void *rows, void *at, uint64 nl, void *arg, SiftErrBuf *err) { CF_TRY(err, ((SiftCsegFoundFn) fn_ptr)((uint32) value, rows, at, (uint32) nl, arg)); }
void sift_pg_f1_attname(void *ptr, int64 attno, void **out_result) { *out_result = (void *) NameStr(TupleDescAttr(RelationGetDescr((Relation) ptr), (int) attno - 1)->attname); }
void sift_pg_f1_attno(void *ptr, void *ptr2, uint64 *out_result) { *out_result = (uint64) (int64) (((const SiftColDef *) ptr)->path[0] != '\0' ? 0 : ((Relation) ptr2)->rd_index->indkey.values[((const SiftColDef *) ptr)->attno - 1]); }
void sift_pg_f1_atttypid(void *ptr, int64 attno, uint64 *out_result) { *out_result = TupleDescAttr(RelationGetDescr((Relation) ptr), (int) attno - 1)->atttypid; }
void sift_pg_f1_index_options(void *ptr, uint64 *out_result, bool *out_flag, bool *out_flag2, bool *out_flag3, bool *out_flag4, int64 *out_num) {
	Relation	idx = ptr;
	*out_flag = sift_col_options_key_order_auto(idx), *out_flag2 = sift_col_options_key_cut_auto(idx);
	*out_flag3 = sift_col_options(idx)->dict_lookup == SIFT_COL_DICT_AUTO;
	*out_result = (*out_flag4 = sift_col_row_key_on(idx), *out_num = sift_col_options(idx)->array_lengths, sift_scope_specs(idx) != NULL);
}
void sift_pg_f1_index_attribute(void *ptr, int64 position, uint64 *out_result, int64 *out_position, int64 *out_num, bool *out_flag, void **out_ptr, uint64 *out_value, int64 *out_num2, int64 *out_num3) {
	*out_ptr = ptr; *out_position = position;
	Relation	idx = *out_ptr;
	Form_pg_attribute a = TupleDescAttr(RelationGetDescr(idx), (int) *out_position);
	*out_result = (*out_position = idx->rd_index->indkey.values[*out_position], *out_num = a->attlen, *out_flag = a->attbyval, *out_ptr = (void *) NameStr(a->attname), *out_value = idx->rd_index->indrelid, *out_num2 = idx->rd_index->indnatts, *out_num3 = IndexRelationGetNumberOfKeyAttributes(idx), a->atttypid);
}
void sift_pg_f1_scope_time_leaf(void *ptr, int64 scope, uint64 *out_result, int64 *out_num) { *out_result = (*out_num = ((const SiftColRel *) ptr)->scope_leaf[scope], (uint64) (int64) sift_scope_time_leaf(((const SiftColRel *) ptr)->schema->cols, ((const SiftColRel *) ptr)->schema->ncols)); }
void sift_pg_f1_hook(void *head) {
	((SiftScopeFillHead *) head)->hook = (SiftColFill){.batch = r3_hook_batch, .stamp = r3_hook_stamp, .scope_journals = r3_hook_scope_journals, .scope_stamp = r3_hook_scope_stamp, .end = r3_hook_end};
}
void sift_pg_f1_xmin(void *snap, uint64 *out_result) { *out_result = ((Snapshot) snap)->xmin; }
void sift_pg_f1_meta_floor_get(void *ptr, void *meta, int64 scope, void **out_result) { *out_result = (void *) memcpy(ptr, &((const SiftMetaPageData *) meta)->scope_floor[scope * SIFT_SCOPE_JOURNALS], SIFT_SCOPE_JOURNALS * sizeof(SiftConnStamp)); }
void sift_pg_f1_meta_floor_set(void *meta, int64 scope, void *stamp) {
	SiftMetaPageData *m = meta;
	if (memcmp(&m->scope_floor[scope * SIFT_SCOPE_JOURNALS], stamp, SIFT_SCOPE_JOURNALS * sizeof(SiftConnStamp)) != 0)
	m->scope_paid[scope] = 0;
	memcpy(&m->scope_floor[scope * SIFT_SCOPE_JOURNALS], stamp, SIFT_SCOPE_JOURNALS * sizeof(SiftConnStamp));
}
void sift_pg_f1_conn_fill_begin_rs(void *ptr, uint64 *out_result, void **out_ptr) {
	*out_ptr = ptr;
	*(SiftColFill *) *out_ptr = (SiftColFill){.batch = r3_conn_fill_batch_cb, .stamp = sift_rs_conn_fill_stamp_cb, .end = r3_conn_fill_end_cb};
	*out_result = 0;
}
void sift_pg_f1_zone_range(void *mn, void *mx, uint64 value, int64 lo, int64 hi, void *ptr) {
	sift_colk->zone_range(mn, mx, (uint32) value, lo, hi, ptr);
}
void sift_pg_f1_zone_notnull(void *nnull, void *nvals, uint64 value, void *keep) {
	sift_colk->zone_notnull(nnull, nvals, (uint32) value, keep);
}
void sift_pg_f1_zone_set(void *set, uint64 value, void *fold, void *keep) {
	sift_colk->zone_set(set, (uint32) value, fold, keep);
}
void sift_pg_f1_rd_locator(void *seg, uint64 *out_result, uint64 *out_value) { *out_result = (*out_value = ((const SiftColSegment *) seg)->index->rd_locator.relNumber, ((const SiftColSegment *) seg)->index->rd_locator.dbOid); }
void sift_pg_f1_unit(void *ptr, uint64 value, void **out_result) {
	const SiftColSegment *seg = ptr;
	const SiftColDvUnit *dv = seg->dv ? seg->dv->unit(seg->dv, seg, (uint32) value) : NULL;
	*out_result = (void *) (dv ? dv->bits : NULL);
}
void sift_pg_f1_fill_u(void *ptr, void *seg, uint64 value) {
	((SiftCUnitView *) ptr)->fill = r3_unit_view_fill;
	((SiftCUnitView *) ptr)->fill_seg = seg;
	((SiftCUnitView *) ptr)->fill_u = (uint32) value;
}
void sift_pg_f1_look(void *ptr, int64 kind) {
	((DictLook *) ptr)->look = (SiftCDictLook){kind <= 1 ? r3_look_find : NULL, kind == 0 || kind == 2 ? r3_look_match : kind == 1 ? r3_look_match_blocks : NULL, r3_look_str};
}
void sift_pg_f1_dict_count(void *view, void *ptr, uint64 *out_result, void **out_view) {
	*out_view = view;
	*(SiftColDict *) *out_view = (SiftColDict){.n = ((DictLook *) ptr)->n, .get = r3_lazy_get, .gctx = ptr};
	*out_result = 0;
}
void sift_pg_f1_pg_prng_seed(void *state, uint64 seed) { pg_prng_seed((pg_prng_state *) state, seed); }
void sift_pg_f1_pg_prng_uint64_range(void *state, uint64 lo, uint64 hi, uint64 *out_result) { *out_result = pg_prng_uint64_range((pg_prng_state *) state, lo, hi); }

void sift_col_set_option(Relation index, const char *name, const char *value) { write_options(index, list_make1(makeDefElem((char *) name, value ? (Node *) makeString(pstrdup(value)) : NULL, -1)), value == NULL, true); }
void sift_col_set_options(Relation index, List *defs) { write_options(index, defs, false, false); }
void sift_cseg_probe_init(void) {
	sift_gprobe_ok = r3_probe_ok;
	sift_gprobe_open = r3_probe_open;
	sift_gprobe_close = r3_probe_close;
	sift_gprobe_key = r3_probe_key;
}
