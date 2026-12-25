#pragma GCC diagnostic ignored "-Wmissing-prototypes"
/*
 * src/host_pg/f1_pg_keycols.c - PostgreSQL key-column hooks for Format 1.
 */
#include "host_pg/col_f1_rs.h"
#include <math.h>
#include "access/reloptions.h"
#include "catalog/indexing.h"
#include "catalog/pg_am.h"
#include "catalog/pg_statistic.h"
#include "executor/spi.h"
#include "storage/proc.h"
#include "utils/varlena.h"
#include "col/f1/keycols/int.h"
#include "col/f1/ktab.h"
#include "col/shred/shred.h"
#include "core/f1/store/store.h"
#include "core/hash.h"
#include "core/maint/maint.h"
static bool
option_holds(Datum options, const char *name, const char *value) {
	ListCell   *lc;
	foreach(lc, untransformRelOptions(options)) {
		DefElem    *d = lfirst(lc);
		if (strcmp(d->defname, name) == 0)
			return value != NULL && strcmp(defGetString(d), value) == 0;
	}
	return value == NULL;
}
static void
write_options(Relation index, List *defs, bool reset, bool validate) {
	Relation	pgclass = table_open(RelationRelationId, RowExclusiveLock);
	HeapTuple	tuple,
				newtuple;
	ItemPointerData otid;
	Datum		old,
				newopts,
				values[Natts_pg_class] = {0};
	bool		isnull,
				nulls[Natts_pg_class] = {false},
				repl[Natts_pg_class] = {false};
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
	if (todo == NIL) {
		UnlockTuple(pgclass, &otid, InplaceUpdateTupleLock);
		ReleaseSysCache(tuple);
		table_close(pgclass, RowExclusiveLock);
		return;
	}
	newopts = transformRelOptions(isnull ? (Datum) 0 : old, todo, NULL, NULL, false, reset);
	if (validate)
		(void) index_reloptions(index->rd_indam->amoptions, newopts, true);
	values[Anum_pg_class_reloptions - 1] = newopts;
	nulls[Anum_pg_class_reloptions - 1] = newopts == (Datum) 0;
	repl[Anum_pg_class_reloptions - 1] = true;
	newtuple = heap_modify_tuple(tuple, RelationGetDescr(pgclass), values, nulls, repl);
	sift_cat_update(pgclass, newtuple);
	UnlockTuple(pgclass, &otid, InplaceUpdateTupleLock);
	heap_freetuple(newtuple);
	ReleaseSysCache(tuple);
	table_close(pgclass, RowExclusiveLock);
	CommandCounterIncrement();
	sift_maint_options_written(index);
}
void sift_col_set_option(Relation index, const char *name, const char *value) {
	write_options(index, list_make1(makeDefElem((char *) name, value ? (Node *) makeString(pstrdup(value)) : NULL, -1)), value == NULL, true);
}
void sift_col_set_options(Relation index, List *defs) {
	write_options(index, defs, false, false);
}
static double
sampled_density(Relation heap, BlockNumber nblocks) {
	BufferAccessStrategy strategy = GetAccessStrategy(BAS_BULKREAD);
	BlockNumber step = Max(nblocks / 32, 1);
	double		rows = 0;
	int			pages = 0;
	for (BlockNumber blkno = 0; blkno < nblocks && pages < 32; blkno += step, pages++) {
		Buffer		buf = ReadBufferExtended(heap, MAIN_FORKNUM, blkno, RBM_NORMAL, strategy);
		Page		page;
		LockBuffer(buf, BUFFER_LOCK_SHARE);
		page = BufferGetPage(buf);
		if (!PageIsNew(page))
			for (OffsetNumber off = FirstOffsetNumber; off <= PageGetMaxOffsetNumber(page); off++) {
				ItemId		lp = PageGetItemId(page, off);
				if (ItemIdIsNormal(lp) && (((HeapTupleHeader) PageGetItem(page, lp))->t_infomask & HEAP_XMAX_INVALID))
					rows++;
			}
		UnlockReleaseBuffer(buf);
	}
	FreeAccessStrategy(strategy);
	return pages > 0 ? rows / pages : 0;
}
double
keycols_heap_rows(Relation heap) {
	BlockNumber pages;
	double		tuples,
				allvis;
	BlockNumber nblocks = RelationGetNumberOfBlocks(heap);
	if (heap->rd_rel->reltuples < 0 || heap->rd_rel->relpages == 0)
		return nblocks * sampled_density(heap, nblocks);
	table_relation_estimate_size(heap, NULL, &pages, &tuples, &allvis);
	return tuples;
}
bool
keycols_col_stats(Relation heap, AttrNumber hatt, double *ndistinct, double *corr, int32 *width) {
	HeapTuple	tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(RelationGetRelid(heap)), Int16GetDatum(hatt), BoolGetDatum(false));
	AttStatsSlot sslot;
	if (tp == NULL)
		return false;
	*ndistinct = ((Form_pg_statistic) GETSTRUCT(tp))->stadistinct;
	if (*ndistinct < 0)
		*ndistinct = -*ndistinct * keycols_heap_rows(heap);
	*width = ((Form_pg_statistic) GETSTRUCT(tp))->stawidth;
	*corr = 1.0;
	if (get_attstatsslot(&sslot, tp, STATISTIC_KIND_CORRELATION, InvalidOid, ATTSTATSSLOT_NUMBERS)) {
		if (sslot.nnumbers > 0)
			*corr = fabs(sslot.numbers[0]);
		free_attstatsslot(&sslot);
	}
	ReleaseSysCache(tp);
	return true;
}
typedef struct KeycolsRelInfoC {
	const SiftColSchema *schema;
	const SiftCPaggSpec *pagg;
	bool		key_cut;
	int			ncut;
	int			cut[8];
	int			indnatts;
	int			indnkeyatts;
} KeycolsRelInfoC;
SiftStatus
sift_r3_kc_rel_info(Relation index, KeycolsRelInfoC *out, SiftErrBuf *err) {
	CF_TRY(err,
		const SiftColRel *rel = sift_col_rel_private(index, CurrentMemoryContext);
		memset(out, 0, sizeof(*out));
		out->schema = rel->schema;
		out->pagg = &rel->f1->pagg;
		out->key_cut = sift_col_key_cut(rel);
		out->ncut = rel->f1->ncut;
		for (int i = 0; i < rel->f1->ncut && i < 8; i++)
			out->cut[i] = rel->f1->cut[i];
		out->indnatts = index->rd_index->indnatts;
		out->indnkeyatts = IndexRelationGetNumberOfKeyAttributes(index);
	);
}
const char *sift_r3_kc_leaf_name(Relation index, AttrNumber attno) {
	return NameStr(TupleDescAttr(RelationGetDescr(index), attno - 1)->attname);
}
AttrNumber sift_r3_kc_heap_attno(Relation index, const SiftColDef *d) {
	return d->path[0] != '\0' ? 0 : index->rd_index->indkey.values[d->attno - 1];
}
const char *sift_r3_kc_attr_name(Relation heap, AttrNumber hatt) {
	return NameStr(TupleDescAttr(RelationGetDescr(heap), hatt - 1)->attname);
}
Oid sift_r3_kc_attr_type(Relation index, AttrNumber attno) {
	return TupleDescAttr(RelationGetDescr(index), attno - 1)->atttypid;
}
SiftStatus sift_r3_kc_is_fk(Relation heap, AttrNumber hatt, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_attr_is_fk(heap, hatt));
}
SiftStatus sift_r3_kc_is_unique(Relation heap, AttrNumber hatt, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_attr_is_unique(heap, hatt));
}
SiftStatus sift_r3_kc_col_stats(Relation heap, AttrNumber hatt, double *ndistinct, double *corr, int32 *width, bool *ok_out, SiftErrBuf *err) {
	CF_TRY(err, *ok_out = keycols_col_stats(heap, hatt, ndistinct, corr, width));
}
SiftStatus
sift_r3_kc_col_nullfrac(Relation heap, AttrNumber hatt, double *out, SiftErrBuf *err) {
	CF_TRY(err,
		HeapTuple	tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(RelationGetRelid(heap)), Int16GetDatum(hatt), BoolGetDatum(false));
		if (tp == NULL)
			*out = 0;
		else {
			*out = ((Form_pg_statistic) GETSTRUCT(tp))->stanullfrac;
			ReleaseSysCache(tp);
		}
	);
}
SiftStatus sift_r3_kc_heap_rows(Relation heap, double *out, SiftErrBuf *err) {
	CF_TRY(err, *out = keycols_heap_rows(heap));
}
static double
est_col_bytes(Relation heap, const FormData_pg_attribute *att, double d, int32 width) {
	return Min(width, log2(Max(d, 2)) / 8 + (att->attbyval ? 0 : width * d / Max(keycols_heap_rows(heap), 1)));
}
SiftStatus
sift_r3_kc_est_index_bytes(Relation heap, Relation index, double *out, SiftErrBuf *err) {
	CF_TRY(err,
		double		bytes = 0;
		for (int i = 0; i < index->rd_index->indnatts; i++) {
			AttrNumber	hatt = index->rd_index->indkey.values[i];
			Form_pg_attribute att = TupleDescAttr(RelationGetDescr(index), i);
			double		d, corr;
			int32		width;
			if (hatt == 0 || !keycols_col_stats(heap, hatt, &d, &corr, &width))
				bytes += att->attlen > 0 ? att->attlen : 32;
			else
				bytes += est_col_bytes(heap, att, d, width);
		}
		*out = bytes;
	);
}
SiftStatus
sift_r3_kc_analyze_if_unknown(Relation heap, Relation index, SiftErrBuf *err) {
	CF_TRY(err,
		AttrNumber	hatt = index->rd_index->indkey.values[0];
		if (hatt != 0 && sift_catalog_write_ok() &&
			!ReindexIsProcessingIndex(RelationGetRelid(index)) &&
			!ReindexIsProcessingHeap(RelationGetRelid(heap)) &&
			!SearchSysCacheExists3(STATRELATTINH, ObjectIdGetDatum(RelationGetRelid(heap)), Int16GetDatum(hatt), BoolGetDatum(false)) &&
			keycols_heap_rows(heap) >= GORD_AUTO_ROWS) {
			StringInfoData cmd;
			const char *sep = "";
			initStringInfo(&cmd);
			appendStringInfo(&cmd, "ANALYZE %s.%s (", quote_identifier(sift_namespace_name(RelationGetNamespace(heap))), quote_identifier(RelationGetRelationName(heap)));
			for (int i = 0; i < index->rd_index->indnatts; i++) {
				AttrNumber	att = index->rd_index->indkey.values[i];
				if (att == 0)
					continue;
				appendStringInfo(&cmd, "%s%s", sep, quote_identifier(get_attname(RelationGetRelid(heap), att, false)));
				sep = ", ";
			}
			appendStringInfoChar(&cmd, ')');
			if (SPI_connect() == SPI_OK_CONNECT) {
				(void) SPI_execute(cmd.data, false, 0);
				SPI_finish();
				CommandCounterIncrement();
			}
		}
	);
}
SiftStatus sift_r3_kc_set_option(Relation index, const char *name, const char *value, SiftErrBuf *err) {
	CF_TRY(err, sift_col_set_option(index, name, value));
}
SiftStatus
sift_r3_kc_opt_str(Relation index, int which, const char **out, SiftErrBuf *err) {
	CF_TRY(err,
		switch (which) {
		case 0:
			*out = sift_col_options_key_order(index);
			break;
		case 1:
			*out = sift_col_options_key_columns(index);
			break;
		case 2:
			*out = sift_col_options_order_array_columns(index);
			break;
		case 3:
			*out = sift_col_options_point_tid_columns(index);
			break;
		case 4:
			*out = sift_col_options_paths_raw(index);
			break;
		case 5:
			*out = sift_col_options_preagg(index);
			break;
		case 6:
			*out = sift_col_options_rollup_columns(index);
			break;
		case 7:
			*out = sift_col_options_order_array_group(index);
			break;
		case 8:
			*out = sift_col_options_key_cut(index);
			break;
		case 9:
			*out = sift_col_options_row_key(index);
			break;
		default:
			*out = NULL;
			break;
		}
	);
}
void
sift_r3_kc_opt_flags(Relation index, bool *key_order_auto, bool *key_cut_auto, bool *dict_lookup_auto, bool *row_key_on, int *arrlen_mode, bool *has_scope) {
	*key_order_auto = sift_col_options_key_order_auto(index);
	*key_cut_auto = sift_col_options_key_cut_auto(index);
	*dict_lookup_auto = sift_col_options(index)->dict_lookup == SIFT_COL_DICT_AUTO;
	*row_key_on = sift_col_row_key_on(index);
	*arrlen_mode = sift_col_options(index)->array_lengths;
	*has_scope = sift_scope_specs(index) != NULL;
}
bool sift_r3_kc_is_time_oid(Oid ty) { return ty == DATEOID || ty == TIMESTAMPOID || ty == TIMESTAMPTZOID; }
SiftStatus sift_r3_kc_try_lock_heap(Relation index, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = ConditionalLockRelationOid(index->rd_index->indrelid, ShareUpdateExclusiveLock));
}
SiftStatus
sift_r3_kc_open_heap(Relation index, bool push_snap, Relation *heap_out, bool *pushed_out, SiftErrBuf *err) {
	CF_TRY(err,
		*heap_out = table_open(index->rd_index->indrelid, AccessShareLock);
		*pushed_out = false;
		if (push_snap && !ActiveSnapshotSet()) {
			PushActiveSnapshot(GetTransactionSnapshot());
			*pushed_out = true;
		}
	);
}
SiftStatus
sift_r3_kc_close_heap(Relation heap, bool pop_snap, SiftErrBuf *err) {
	CF_TRY(err,
		if (pop_snap)
			PopActiveSnapshot();
		table_close(heap, NoLock);
	);
}
SiftStatus
sift_r3_kc_redecide_notice(Relation index, const char *what, SiftErrBuf *err) {
	CF_TRY(err,
		ereport(NOTICE,
				(errmsg("sift_col index \"%s\": the rewrite chooses again from the data: %s", RelationGetRelationName(index), what),
				 errdetail("Rows appended since the build change what the defaults choose; an option you wrote is never changed."),
				 errhint("ALTER INDEX %s SET (point_tid_columns = 'off') keeps a choice off; the other options do the same.", sift_col_index_ref(index))));
	);
}
SiftStatus sift_r3_kc_ktab_spec(const SiftColSchema *schema, SiftCPaggSpec *spec, SiftErrBuf *err) {
	CF_TRY(err, sift_ktab_spec(schema, spec));
}
SiftStatus
sift_r3_kc_auto_paths_jsonb(Relation heap, Relation index, const SiftColSample *sample, char *buf, Size cap, Size *len_out, SiftErrBuf *err) {
	CF_TRY(err,
		StringInfoData spec;
		int			ncols = 0, ngroups = 0;
		initStringInfo(&spec);
		for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(index); i++) {
			Form_pg_attribute att = TupleDescAttr(RelationGetDescr(index), i);
			AttrNumber	hatt = index->rd_index->indkey.values[i];
			char	   *one;
			if (att->atttypid != JSONBOID || hatt == 0)
				continue;
			one = sift_col_suggest_spec(heap, hatt, NameStr(att->attname), SIFT_COL_AUTO_PATHS_SAMPLE, &ncols, &ngroups, sample);
			if (one != NULL && spec.len + (spec.len ? 2 : 0) + strlen(one) <= cap)
				appendStringInfo(&spec, "%s%s", spec.len ? ", " : "", one);
		}
		*len_out = Min((Size) spec.len, cap);
		if (*len_out > 0)
			memcpy(buf, spec.data, *len_out);
		pfree(spec.data);
	);
}
SiftStatus
sift_r3_kc_unique_corr(Relation heap, AttrNumber hatt, bool *follows_out, SiftErrBuf *err) {
	CF_TRY(err,
		HeapTuple	tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(RelationGetRelid(heap)), Int16GetDatum(hatt), BoolGetDatum(false));
		bool		follows = true;
		if (tp != NULL) {
			AttStatsSlot sslot;
			if (get_attstatsslot(&sslot, tp, STATISTIC_KIND_CORRELATION, InvalidOid, ATTSTATSSLOT_NUMBERS)) {
				follows = sslot.nnumbers > 0 && fabs(sslot.numbers[0]) >= 0.9;
				free_attstatsslot(&sslot);
			}
			ReleaseSysCache(tp);
		}
		*follows_out = follows;
	);
}
SiftStatus sift_r3_kc_heap_nblocks(Relation heap, uint32 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = RelationGetNumberOfBlocks(heap));
}
SiftStatus
sift_r3_kc_arrlen_has_array(Relation index, bool *has_out, SiftErrBuf *err) {
	CF_TRY(err,
		bool		has = false;
		for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(index) && !has; i++)
			has = sift_col_is_array_type(TupleDescAttr(RelationGetDescr(index), i)->atttypid);
		*has_out = has;
	);
}
SiftStatus
sift_r3_kc_group_btree(Relation heap, Relation index, AttrNumber hatt, Oid *oid_out, const char **name_out, SiftErrBuf *err) {
	CF_TRY(err,
		const SiftColRel *rel = sift_col_rel_private(index, CurrentMemoryContext);
		Bitmapset  *orders = NULL;
		Oid			found = InvalidOid;
		ListCell   *lc;
		for (int c = 0; c < rel->schema->ncols; c++) {
			const SiftColDef *d = &rel->schema->cols[c];
			AttrNumber	att = d->path[0] != '\0' ? 0 : index->rd_index->indkey.values[d->attno - 1];
			if (d->parent < 0 && att != 0 && sift_cgord_leaf_ok(rel->schema, d) && sift_cgord_leaf_time(d))
				orders = bms_add_member(orders, att);
		}
		foreach(lc, RelationGetIndexList(heap)) {
			HeapTuple	t = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(lfirst_oid(lc)));
			if (HeapTupleIsValid(t)) {
				Form_pg_index ix = (Form_pg_index) GETSTRUCT(t);
				if (!OidIsValid(found) && ix->indisvalid && !ix->indisunique && ix->indnkeyatts >= 2 &&
					get_rel_relam(ix->indexrelid) == BTREE_AM_OID &&
					((ix->indkey.values[0] == hatt && bms_is_member(ix->indkey.values[1], orders)) ||
					 (ix->indkey.values[1] == hatt && bms_is_member(ix->indkey.values[0], orders))))
					found = ix->indexrelid;
				ReleaseSysCache(t);
			}
		}
		bms_free(orders);
		*oid_out = found;
		*name_out = OidIsValid(found) ? get_rel_name(found) : NULL;
	);
}
SiftStatus
sift_r3_kc_text_loc_cmp(Relation index, AttrNumber attno, bool *is_loc_out, SiftErrBuf *err) {
	CF_TRY(err,
		Oid			coll = TupleDescAttr(RelationGetDescr(index), attno - 1)->attcollation;
		*is_loc_out = varstr_cmp("a", 1, "B", 1, coll) < 0;
	);
}
static double
r3_int_range_bits(Relation heap, AttrNumber hatt, Form_pg_attribute att) {
	HeapTuple	tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(RelationGetRelid(heap)), Int16GetDatum(hatt), BoolGetDatum(false));
	AttStatsSlot sslot;
	double		bits = att->attlen * 8.0;
	if (tp == NULL)
		return bits;
	if (att->attbyval && get_attstatsslot(&sslot, tp, STATISTIC_KIND_HISTOGRAM, InvalidOid, ATTSTATSSLOT_VALUES) && sslot.nvalues > 1) {
		int64		lo = att->attlen == 2 ? DatumGetInt16(sslot.values[0]) : att->attlen == 4 ? DatumGetInt32(sslot.values[0]) : DatumGetInt64(sslot.values[0]);
		int64		hi = att->attlen == 2 ? DatumGetInt16(sslot.values[sslot.nvalues - 1]) : att->attlen == 4 ? DatumGetInt32(sslot.values[sslot.nvalues - 1]) : DatumGetInt64(sslot.values[sslot.nvalues - 1]);
		bits = Min(bits, log2((double) hi - (double) lo + 2));
		free_attstatsslot(&sslot);
	}
	ReleaseSysCache(tp);
	return bits;
}
SiftStatus
sift_r3_kc_point_base_bytes(Relation heap, Relation index, double *out, SiftErrBuf *err) {
	CF_TRY(err,
		const SiftColSchema *schema = sift_col_rel_private(index, CurrentMemoryContext)->schema;
		double		bytes = 0.4;
		for (int i = 0; i < index->rd_index->indnatts; i++) {
			AttrNumber	hatt = index->rd_index->indkey.values[i];
			Form_pg_attribute att = TupleDescAttr(RelationGetDescr(index), i);
			double		d, corr;
			int32		width;
			int			paths = 0;
			for (int c = 0; att->atttypid == JSONBOID && c < schema->ncols; c++)
				paths += schema->cols[c].attno == i + 1 && sift_col_def_has_kinds(&schema->cols[c]);
			if (paths > 0)
				bytes += paths;
			else if (hatt == 0 || !keycols_col_stats(heap, hatt, &d, &corr, &width))
				bytes += att->attlen > 0 ? att->attlen : 16;
			else if (att->attbyval && att->attlen > 0 && att->atttypid != FLOAT4OID && att->atttypid != FLOAT8OID)
				bytes += corr >= 0.9 ? 1.5 : Min(r3_int_range_bits(heap, hatt, att) / 8, att->attlen);
			else
				bytes += Max(1.0, est_col_bytes(heap, att, d, width));
		}
		*out = bytes;
	);
}
SiftStatus
sift_r3_kc_int_range_bits(Relation heap, AttrNumber hatt, int16 *attlen_out, double *bits_out, SiftErrBuf *err) {
	CF_TRY(err,
		Form_pg_attribute att = TupleDescAttr(RelationGetDescr(heap), hatt - 1);
		*attlen_out = att->attlen;
		*bits_out = r3_int_range_bits(heap, hatt, att);
	);
}
SiftStatus
sift_r3_kc_heap_tuples_est(Relation heap, double *out, SiftErrBuf *err) {
	CF_TRY(err,
		BlockNumber pages;
		double		tuples, allvis;
		table_relation_estimate_size(heap, NULL, &pages, &tuples, &allvis);
		*out = tuples;
	);
}
bool sift_col_key_attr(Relation heap, AttrNumber hatt, const SiftColSchema *schema, const SiftColDef *d) {
	CF_RET(NULL, bool, false, sift_rs_col_key_attr(heap, hatt, schema, d,&_cf_o, &_sift_eb));
}
const char *sift_col_scope_key(Relation heap, Relation index, bool build) { CF_RET(index, const char *, NULL, sift_rs_col_scope_key(heap, index, build,&_cf_o, &_sift_eb)); }
bool sift_col_auto_keys(Relation heap, Relation index) {
	CF_RET(index, bool, false, sift_rs_col_auto_keys(heap, index,&_cf_o, &_sift_eb));
}
bool sift_col_redecide_busy(Relation index) {
	CF_RET(index, bool, false, sift_rs_col_redecide_busy(index,&_cf_o, &_sift_eb));
}
void sift_col_auto_redecide(Relation index) { SIFT_RS_CALL(index, sift_rs_col_auto_redecide(index, &_sift_eb)); }
bool sift_col_auto_keys_merge(Relation index, const SiftSegEntry *in, int n) {
	CF_RET(index, bool, false, sift_rs_col_auto_keys_merge(index, in, n,&_cf_o, &_sift_eb));
}
void sift_col_pagg_rewrite(Relation index, const SiftSegEntry *in, int n, SiftCPaggSpec *spec) { SIFT_RS_CALL(index, sift_rs_col_pagg_rewrite(index, in, n, spec, &_sift_eb)); }
void sift_col_auto_keys_report(Relation index) { SIFT_RS_CALL(index, sift_rs_col_auto_keys_report(index, &_sift_eb)); }
void sift_col_auto_paths(Relation heap, Relation index, const SiftColSample *sample) { SIFT_RS_CALL(index, sift_rs_col_auto_paths(heap, index, sample, &_sift_eb)); }
void sift_col_auto_cube(Relation heap, Relation index) { SIFT_RS_CALL(index, sift_rs_col_auto_cube(heap, index, &_sift_eb)); }
void sift_col_auto_arrlen(Relation index) { SIFT_RS_CALL(index, sift_rs_col_auto_arrlen(index, &_sift_eb)); }
void sift_col_auto_rows(Relation heap, Relation index) { SIFT_RS_CALL(index, sift_rs_col_auto_rows(heap, index, &_sift_eb)); }
const char *sift_col_group_reason(Relation heap, Relation index, const char *name) { CF_RET(index, const char *, NULL, sift_rs_col_group_reason(heap, index, name,&_cf_o, &_sift_eb)); }
void sift_col_auto_gorder(Relation heap, Relation index, bool layout) { SIFT_RS_CALL(index, sift_rs_col_auto_gorder(heap, index, layout, &_sift_eb)); }
void sift_col_auto_point(Relation heap, Relation index) { SIFT_RS_CALL(index, sift_rs_col_auto_point(heap, index, &_sift_eb)); }
BlockNumber sift_col_build_gap(Relation heap, Relation index) {
	CF_RET(index, BlockNumber, 0, sift_rs_col_build_gap(heap, index,&_cf_o, &_sift_eb));
}
