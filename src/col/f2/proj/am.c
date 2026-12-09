#include "postgres.h"

#include "access/sysattr.h"
#include "catalog/pg_index.h"
#include "catalog/pg_proc_d.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "fmgr.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/lsyscache.h"

#include "col/api/rel.h"
#include "col/api/schema.h"
#include "col/f2/agg/proj/key.h"
#include "col/f2/derived/proj.h"
#include "col/f2/part/format.h"
#include "col/f2/store/schema.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "table/f2/slot.h"

PG_FUNCTION_INFO_V1(sift_proj_handler);

static bool
bad_pred_function(Oid function, void *arg)
{
	return function >= FirstNormalObjectId || !get_func_leakproof(function) || func_volatile(function) != PROVOLATILE_IMMUTABLE;
}

static bool
bad_predicate(Node *node, void *arg)
{
	if (node == NULL)
		return false;
	return check_functions_in_node(node, bad_pred_function, NULL) || expression_tree_walker(node, bad_predicate, NULL);
}

bool
sift_derived_proj_orderable(Oid type, Oid collid)
{
	switch (type)
	{
		case INT2OID:
		case INT4OID:
		case INT8OID:
		case DATEOID:
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
		case BOOLOID:
		case FLOAT4OID:
		case FLOAT8OID:
		case UUIDOID:
			return true;
		case TEXTOID:
		case VARCHAROID:
			return sift_proj_type_supported(type, collid, true);
		default:
			return false;
	}
}

bool
sift_derived_proj_spec(Relation index, const SiftDerivedBase *base, const SiftProjColumns *cols, SiftProjSpec *spec, bool creating)
{
	int         nkeys = IndexRelationGetNumberOfKeyAttributes(index);
	TupleDesc   td = RelationGetDescr(index);
	List       *predicate = RelationGetIndexPredicate(index);
	const char *reason = NULL;

	*spec = (SiftProjSpec) {.kind = SIFT_PROJ_SORT,.nkeys = nkeys,.distinct_leaf = -1,.all_columns = sift_derived_include_all(index)};
	if (RelationGetIndexExpressions(index) != NIL)
		reason = "Sort keys must be columns.";
	else if (nkeys > sift_limit(key_order_cols, SIFT_KEY_ORDER_MAX))
		reason = psprintf("A projection can sort by at most %d columns.", (int) sift_limit(key_order_cols, SIFT_KEY_ORDER_MAX));
	else if (td->natts > sift_limit(proj_cols, SIFT_PROJ_MAX_COLS))
		reason = "The index has too many key and included columns.";
	else if (bad_predicate((Node *) predicate, NULL))
		reason = "A projection predicate must use immutable, leakproof built-in functions.";
	for (int i = 0; reason == NULL && i < td->natts; i++)
	{
		int         leaf = base->leaf[index->rd_index->indkey.values[i]];

		if (!cols->col[leaf].usable)
			reason = "Key and included columns must have scalar columnar values.";
		else if (i >= nkeys)
			spec->include[spec->ninclude++] = leaf;
		else if (!sift_derived_proj_orderable(TupleDescAttr(td, i)->atttypid, index->rd_indcollation[i]))
			reason = "A sort key needs a supported type and bytewise collation.";
		else
			spec->key[i] = (SiftProjKey) {.leaf = leaf,.desc = (index->rd_indoption[i] & INDOPTION_DESC) != 0,
				.nulls_first = (index->rd_indoption[i] & INDOPTION_NULLS_FIRST) != 0};
	}
	for (int bit = -1; reason == NULL && (bit = bms_next_member(base->required, bit)) >= 0;)
		if (!cols->col[base->leaf[bit + FirstLowInvalidHeapAttributeNumber]].usable)
			reason = "A projection predicate must use scalar columnar values.";
	if (reason == NULL && sift_proj_layout_width(spec, cols) > SIFT_PROJ_LAYOUT_MAX)
		reason = "The projection is too wide. Use INCLUDE or WITH (include = 'explicit') to select columns.";
	if (creating && reason != NULL)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("unsupported sift_proj index definition"), errdetail("%s", reason)));
	return reason == NULL;
}

typedef struct ProjWriter
{
	Relation    index;
	const SiftDerivedBase *base;
	const SiftProjPartSpec *layout;
	SiftDerivedBuild *build;
	SiftRowBuf *rows;
	const SiftPartDesc *source;
	ExprContext *ecxt;
	ExprState  *qual;
	TupleTableSlot *slot;
	Bitmapset  *pred_attrs;
	bool        where_exc;
	uint64      budget;
} ProjWriter;

static Datum
cell_datum(ProjWriter *w, const SiftRowBuf *rb, int r, int leaf, Form_pg_attribute att, bool *unknown)
{
	const SiftF2Store *store = w->base->store;
	const SiftColDef *def = &store->schema->cols[leaf];
	SiftCell    cell = sift_rowbuf_cell(rb, leaf, r);
	MemoryContext cx = w->ecxt->ecxt_per_tuple_memory;

	if (cell.tag != 0)
	{
		*unknown = true;
		return (Datum) 0;
	}
	if (cell.isnull)
		return (Datum) 0;
	if (store->host->host_kind == SIFT_F2_HOST_TABLE)
	{
		SiftColDeltaPatch patch = {.vlen = cell.slen};

		if (store->kinds[leaf] == SIFT_CELL_INT)
			patch.val.i = cell.i;
		else if (store->kinds[leaf] == SIFT_CELL_F8)
			patch.val.f = cell.f;
		else
			patch.val.s = cell.s;
		return sift_f2_slot_patch_datum(store, att, store->kinds[leaf], store->scales[leaf], &patch, cx);
	}
	else
	{
		SiftColValue values[SIFT_COL_MAX_LANES] = {0};

		for (int l = 0; l < sift_col_def_value_lanes(def); l++)
		{
			SiftCell    c = sift_rowbuf_cell(rb, leaf + l, r);

			values[l] = (SiftColValue) {.isnull = c.isnull,.tag = c.tag,.len = c.slen};
			if (store->kinds[leaf + l] == SIFT_CELL_INT)
				values[l].v.i = c.i;
			else if (store->kinds[leaf + l] == SIFT_CELL_F8)
				values[l].v.f = c.f;
			else
				values[l].v.s = c.s;
		}
		return sift_col_values_datum(def, att->atttypid, att->attlen, att->attbyval, values, cx);
	}
}

static bool
passes(ProjWriter *w, const SiftRowBuf *rb, int r)
{
	int         bit = -1;
	bool        unknown = false;

	if (w->qual == NULL)
		return true;
	ExecClearTuple(w->slot);
	ResetExprContext(w->ecxt);
	while ((bit = bms_next_member(w->pred_attrs, bit)) >= 0)
	{
		int         a = bit + FirstLowInvalidHeapAttributeNumber;
		int         leaf = w->base->leaf[a];

		w->slot->tts_isnull[a - 1] = sift_rowbuf_cell(rb, leaf, r).isnull;
		w->slot->tts_values[a - 1] = cell_datum(w, rb, r, leaf, TupleDescAttr(w->slot->tts_tupleDescriptor, a - 1), &unknown);
	}
	w->where_exc |= unknown;
	if (unknown)
		return false;
	ExecStoreVirtualTuple(w->slot);
	return ExecQual(w->qual, w->ecxt);
}

static void
flush_rows(ProjWriter *w)
{
	const SiftPartSpec *spec = &w->layout->spec;
	uint64      gen = sift_manifest_new_gen(w->index, 1);
	SiftCompressTier tier = w->source->level >= SIFT_MAX_PART_LEVEL ? SIFT_TIER_COLD_L2 : SIFT_TIER_WARM_L1;
	SiftColIn   in[SIFT_PROJ_LAYOUT_MAX];
	SiftRows    rows;
	SiftDerivedRecord record = {.link = {.src_gen = w->source->part_gen,.derived_gen = gen,
		.src_dv_gen = w->source->dv_blk != InvalidBlockNumber ? w->source->dv_gen : 0,.src_ndead = w->source->ndead}};

	sift_rowbuf_sort(w->rows, spec);
	(void) sift_rowbuf_cluster(w->rows, spec, tier);
	rows = sift_rowbuf_rows(w->rows, in, spec);
	rows.bulk_tail = true;
	record.part = sift_part_write_rows(w->index, SIFT_PROJ_PART_ID, gen, w->source->level, tier, &rows);
	sift_uncommitted_guard_track_part(&w->build->guard, &record.part, SIFT_PROJ_PART_ID);
	sift_derived_append(w->build, &record);
	sift_rowbuf_free(w->rows);
	w->rows = sift_rowbuf_new(spec);
	sift_mem_release_os(w->budget);
}

void
sift_derived_proj_build_part(Relation heap, Relation index, const SiftDerivedBase *base, const SiftProjSpec *spec,
							const SiftProjPartSpec *layout, const SiftPartDesc *part, uint32 part_id, SiftDerivedBuild *build)
{
	SiftPartDesc source = *part;
	ProjWriter  w = {.index = index,.base = base,.layout = layout,.build = build,.source = &source,
		.budget = build->budget};
	SiftProjCursor *cursor;
	const SiftRowBuf *rb;
	int         r;
	int         start = build->ledger.n;
	List       *predicate = RelationGetIndexPredicate(index);
	EState     *estate = CreateExecutorState();
	SiftCell    cells[SIFT_PROJ_LAYOUT_MAX];

	if (base->store->host->build_col_map != NULL &&
		base->store->host->build_col_map(base->store, base->rel, sift_part_open_desc(base->rel, part, part_id), CurrentMemoryContext) != NULL)
		return;
	w.rows = sift_rowbuf_new(&layout->spec);
	w.ecxt = GetPerTupleExprContext(estate);
	w.qual = ExecPrepareQual(predicate, estate);
	w.slot = MakeSingleTupleTableSlot(RelationGetDescr(heap), &TTSOpsVirtual);
	memset(w.slot->tts_isnull, true, RelationGetDescr(heap)->natts * sizeof(bool));
	w.ecxt->ecxt_scantuple = w.slot;
	pull_varattnos((Node *) predicate, 1, &w.pred_attrs);

	if (!(part->flags & SIFT_PART_FLAG_DV_SETTLED))
	{
		source.dv_blk = InvalidBlockNumber;
		source.ndead = 0;
	}
	cursor = sift_proj_cursor_open(base->rel, &source, part_id, &base->store->spec, false);
	while (sift_proj_cursor_next(cursor, &rb, &r))
	{
		uint8       key[SIFT_BOUND_BYTES];

		build->base_rows_rescanned++;
		if (!passes(&w, rb, r))
			continue;
		for (int i = 0; i < layout->nlay; i++)
			cells[i] = sift_rowbuf_cell(rb, layout->lay[i].leaf, r);
		for (int k = 0; k < spec->nkeys; k++)
			w.where_exc |= cells[k].tag != 0;
		if (w.rows->n > 0 && w.rows->mem_bytes >= w.budget)
			flush_rows(&w);
		sift_row_key(&layout->spec, cells, rb->tid[r], key);
		sift_rowbuf_add(w.rows, rb->tid[r], FrozenTransactionId, 0, 0, key, cells, NULL);
	}
	sift_proj_cursor_close(cursor);
	if (w.rows->n > 0)
		flush_rows(&w);
	if (build->ledger.n == start)
		sift_derived_append(build, &(SiftDerivedRecord) {.link = {.src_gen = part->part_gen,
			.src_dv_gen = source.dv_blk != InvalidBlockNumber ? source.dv_gen : 0,.src_ndead = source.ndead}});
	for (int i = start; w.where_exc && i < build->ledger.n; i++)
		build->ledger.records[i].link.flags |= SIFT_DERIVED_HAS_WHERE_EXC;
	sift_rowbuf_free(w.rows);
	ExecDropSingleTupleTableSlot(w.slot);
	FreeExecutorState(estate);
}

static IndexBuildResult *
proj_build(Relation heap, Relation index, IndexInfo *info)
{
	Oid         old = sift_derived_base_oid(heap, RelationGetRelid(index));
	SiftDerivedBase base = OidIsValid(old) && old != RelationGetRelid(heap) ? sift_derived_bind(heap, index) : (SiftDerivedBase) {0};
	SiftProjColumns cols;
	SiftProjSpec spec;
	SiftColMetaPageData meta;
	IndexBuildResult *result = palloc0(sizeof(*result));
	bool        sync = !sift_derived_async_build(index);

	if (base.rel == NULL)
		base = sift_derived_choose_base(heap, index, NIL, true, true);
	sift_derived_depend(index, old, base.rel);
	cols = sift_proj_columns_of_store(base.rel, base.store);
	(void) sift_derived_proj_spec(index, &base, &cols, &spec, true);
	sift_col_meta_init(index, SIFT_AM_PROJ, SIFT_F21_DERIVED_INDEX, 0, 0);
	(void) sift_derived_refresh(heap, index, &base, sync, info, NULL);
	sift_fsm_mark_clean_init(index);
	result->heap_tuples = -1;
	if (sync)
	{
		meta = sift_col_meta_read(index);
		result->index_tuples = meta.total_rows;
	}
	else if (!info->ii_Concurrent)
		sift_derived_request(index);
	sift_derived_base_close(&base, heap);
	return result;
}

static void
proj_build_empty(Relation index)
{
	sift_col_meta_init_fork(index, SIFT_AM_PROJ, SIFT_F21_DERIVED_INDEX, 0, 0);
}

Datum
sift_proj_handler(PG_FUNCTION_ARGS)
{
	PG_RETURN_POINTER(sift_derived_routine(proj_build, proj_build_empty));
}
