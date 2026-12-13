#include "postgres.h"
#include "core/spool.h"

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
#include "col/f2/proj/overlay.h"
#include "col/f2/store/schema.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "table/f2/slot.h"

PG_FUNCTION_INFO_V1(sift_proj_handler);

typedef struct SiftProjOptions
{
	SiftDerivedOptions common;
	int         include;
} SiftProjOptions;

static const relopt_parse_elt proj_relopt_tab[] = {
	SIFT_DERIVED_RELOPTS(SiftProjOptions, common),
	{"include", RELOPT_TYPE_ENUM, offsetof(SiftProjOptions, include)}
};

static bytea *
proj_options(Datum opts, bool validate)
{
	static relopt_kind proj_relopt_kind;
	static relopt_enum_elt_def include[] = {
		{"auto", 0}, {"explicit", 1}, {"all", 2}, {NULL, 0}
	};

	if (proj_relopt_kind == 0)
	{
		proj_relopt_kind = sift_derived_register_options();
		add_enum_reloption(proj_relopt_kind, "include", "Columns to store besides the keys", include, 0, NULL, ShareUpdateExclusiveLock);
	}
	return (bytea *) build_reloptions(opts, validate, proj_relopt_kind, sizeof(SiftProjOptions), proj_relopt_tab, lengthof(proj_relopt_tab));
}

#ifdef SIFT_TESTING
extern const void *sift_proj_test_reloptions(const relopt_parse_elt **tab, int *n);

const void *
sift_proj_test_reloptions(const relopt_parse_elt **tab, int *n)
{
	*tab = proj_relopt_tab;
	*n = lengthof(proj_relopt_tab);
	return proj_options((Datum) 0, false);
}
#endif

static bool
proj_include_all(Relation index)
{
	const SiftProjOptions *opts = (const SiftProjOptions *) index->rd_options;
	const int   include = opts != NULL ? opts->include : 0;

	return include == 0 ? IndexRelationGetNumberOfAttributes(index) == IndexRelationGetNumberOfKeyAttributes(index) : include == 2;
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
		case NUMERICOID:
		case BYTEAOID:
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

	*spec = (SiftProjSpec) {.nkeys = nkeys,.all_columns = proj_include_all(index)};
	if (RelationGetIndexExpressions(index) != NIL)
		reason = "Sort keys must be columns.";
	else if (nkeys > sift_limit(key_order_cols, SIFT_KEY_ORDER_MAX))
		reason = psprintf("A projection can sort by at most %d columns.", (int) sift_limit(key_order_cols, SIFT_KEY_ORDER_MAX));
	else if (td->natts > sift_limit(proj_cols, SIFT_PROJ_MAX_COLS))
		reason = "The index has too many key and included columns.";
	else if (!sift_derived_predicate_ok(predicate, true))
		reason = "A projection predicate must use immutable, leakproof built-in functions.";
	for (int i = 0; reason == NULL && i < td->natts; i++)
	{
		AttrNumber  att = index->rd_index->indkey.values[i];
		int         leaf = att > 0 ? base->leaf[att] : -1;

		if (leaf < 0 || !cols->col[leaf].usable)
			reason = "Key and included columns must have scalar columnar values.";
		else
		{
			for (int j = 0; j < nkeys && j < i; j++)
				if (spec->key[j].leaf == leaf)
					reason = "A projection cannot name a column more than once.";
			for (int j = 0; reason == NULL && j < spec->ninclude; j++)
				if (spec->include[j] == leaf)
					reason = "A projection cannot name a column more than once.";
		}
		if (reason != NULL)
			break;
		if (i >= nkeys)
			spec->include[spec->ninclude++] = leaf;
		else if (!sift_derived_proj_orderable(TupleDescAttr(td, i)->atttypid, index->rd_indcollation[i]) ||
				 (TupleDescAttr(td, i)->atttypid == NUMERICOID && cols->col[leaf].kind != SIFT_CELL_INT))
			reason = "A sort key needs a supported type and bytewise collation.";
		else
			spec->key[i] = (SiftProjKey) {.leaf = leaf,.desc = (index->rd_indoption[i] & INDOPTION_DESC) != 0,
				.nulls_first = (index->rd_indoption[i] & INDOPTION_NULLS_FIRST) != 0};
	}
	for (int bit = -1; reason == NULL && (bit = bms_next_member(base->required, bit)) >= 0;)
	{
		int         leaf = base->leaf[bit + FirstLowInvalidHeapAttributeNumber];

		if (leaf < 0 || !cols->col[leaf].usable)
			reason = "A projection predicate must use scalar columnar values.";
	}
	if (reason == NULL && sift_proj_layout_width(spec, cols) > SIFT_PROJ_LAYOUT_MAX)
		reason = "The projection is too wide. Use INCLUDE or WITH (include = 'explicit') to select columns.";
	if (creating && reason != NULL)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("unsupported sift_proj index definition"), errdetail("%s", reason)));
	return reason == NULL;
}

typedef struct ProjWriter
{
	Relation    index;
	const SiftProjPartSpec *layout;
	SiftDerivedBuild *build;
	SiftRowBuf *rows;
	const SiftPartDesc *source;

	SiftSpool  *links;
	bool        where_exc;
	uint64      budget;
} ProjWriter;

static void
flush_rows(ProjWriter *w)
{
	const SiftPartSpec *spec = &w->layout->spec;
	MemoryContext write_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift projection write");
	MemoryContext old = MemoryContextSwitchTo(write_cx);
	uint64		gen = sift_manifest_new_gen(w->index, 1);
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
	MemoryContextSwitchTo(old);
	MemoryContextDelete(write_cx);
	sift_uncommitted_guard_track_part(&w->build->guard, &record.part, SIFT_PROJ_PART_ID);
	sift_spool_write(w->links, &record, sizeof(record));
	sift_rowbuf_free(w->rows);
	w->rows = sift_rowbuf_new(spec);
	sift_mem_release_os(w->budget);
}

static void
proj_read_columns(Relation heap, const SiftDerivedBase *base, const SiftProjPartSpec *layout,
				  const Bitmapset *attrs, bool *want)
{
	const SiftF2Store *store = base->store;
	const int16 *indkey = base->rel == heap ? NULL : base->rel->rd_index->indkey.values;

	for (int i = 0; i < layout->nlay; i++)
		want[layout->lay[i].leaf] = true;
	for (int c = 0; c < store->ncols; c++)
	{
		int			att = store->leaf_attno[c];

		if (indkey != NULL && att > 0)
			att = indkey[att - 1];
		if (att > 0 && bms_is_member(att - FirstLowInvalidHeapAttributeNumber, attrs))
			want[c] = true;
		/* The row buffer decodes every group and all its children together. */
		if (store->spec.parent != NULL && store->spec.parent[c] >= 0)
			want[c] = want[store->spec.parent[c]] = true;
	}
}

static void
proj_write_part(Relation heap, Relation index, const SiftDerivedBase *base, const SiftProjSpec *spec,
							const SiftProjPartSpec *layout, const SiftPartDesc *part, uint32 part_id, SiftDerivedBuild *build)
{
	SiftPartDesc source = *part;
	ProjWriter  w = {.index = index,.layout = layout,.build = build,.source = &source,
		.budget = Max(build->budget / 2, UINT64_C(65536))};
	SiftProjCursor *cursor;
	const SiftRowBuf *rb;
	int         r;

	SiftDerivedPredicate predicate = sift_derived_predicate_begin(heap, RelationGetIndexPredicate(index));
	SiftCell    cells[SIFT_PROJ_LAYOUT_MAX];
	const SiftColRemap *remap = NULL;
	const SiftPartSpec *base_spec = &base->store->spec;
	bool       *want = NULL;

	if (base->store->host->build_col_remap != NULL)
		remap = base->store->host->build_col_remap(base->store, base->rel, sift_part_open_desc(base->rel, part, part_id), CurrentMemoryContext);
	w.rows = sift_rowbuf_new(&layout->spec);
	w.links = sift_spool_budget(BLCKSZ);

	if (!(part->flags & SIFT_PART_FLAG_DV_SETTLED))
	{
		source.dv_blk = InvalidBlockNumber;
		source.ndead = 0;
	}
	cursor = sift_proj_cursor_open(base->rel, &source, part_id, base_spec, false);
	/* A remapped part cannot share one mask between physical reads and logical decoding. */
	if (remap != NULL)
		sift_proj_cursor_remap(cursor, remap);
	else
	{
		want = palloc0_array(bool, base_spec->ncols);
		proj_read_columns(heap, base, layout, predicate.attrs, want);
		sift_proj_cursor_columns(cursor, want);
	}
	while (sift_proj_cursor_next(cursor, &rb, &r))
	{
		uint8       key[SIFT_BOUND_BYTES];
		bool        unknown = false;

		build->base_rows_rescanned++;
		if (!sift_derived_predicate_pass(&predicate, base, rb, r, &unknown))
		{
			w.where_exc |= unknown;
			continue;
		}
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
	if (want != NULL)
		pfree(want);
	if (w.rows->n > 0)
		flush_rows(&w);
	if (sift_spool_len(w.links) == 0)
		sift_derived_append(build, &(SiftDerivedRecord) {.link = {.src_gen = part->part_gen,
			.src_dv_gen = source.dv_blk != InvalidBlockNumber ? source.dv_gen : 0,.src_ndead = source.ndead,
			.flags = w.where_exc ? SIFT_DERIVED_HAS_WHERE_EXC : 0}});
	sift_spool_rewind(w.links);
	for (uint64 off = 0; off < sift_spool_len(w.links); off += sizeof(SiftDerivedRecord))
	{
		SiftDerivedRecord record;

		sift_spool_read(w.links, &record, sizeof(record));
		if (w.where_exc)
			record.link.flags |= SIFT_DERIVED_HAS_WHERE_EXC;
		sift_derived_append(build, &record);
	}
	sift_spool_close(w.links);
	sift_rowbuf_free(w.rows);
	sift_derived_predicate_end(&predicate);
}

typedef struct ProjBuildSpec
{
	SiftProjSpec spec;
	SiftProjPartSpec layout;
} ProjBuildSpec;

static bool
proj_validate(Relation index, const SiftDerivedBase *base, bool creating)
{
	SiftProjColumns cols = sift_proj_columns_of_store(base->rel, base->store);
	SiftProjSpec spec;

	return sift_derived_proj_spec(index, base, &cols, &spec, creating);
}

static void *
proj_prepare(Relation heap, Relation index, const SiftDerivedBase *base, bool creating)
{
	SiftProjColumns cols = sift_proj_columns_of_store(base->rel, base->store);
	ProjBuildSpec *p = palloc(sizeof(*p));

	if (!sift_derived_proj_spec(index, base, &cols, &p->spec, creating))
		return NULL;
	sift_proj_part_spec(base->store, &p->spec, &cols, &p->layout);
	return p;
}

static void
proj_build_part(Relation heap, Relation index, const SiftDerivedBase *base, const void *spec,
				const SiftDerivedSourcePart *source, SiftDerivedBuild *build)
{
	const ProjBuildSpec *p = spec;

	proj_write_part(heap, index, base, &p->spec, &p->layout, &source->part, source->part_id, build);
}

static bool
proj_reuse_part(Relation index, const SiftDerivedSourcePart *source, const SiftDerivedRecord *old)
{
	const SiftPartDesc *part = &source->part;
	SiftProjLink link;

	if (old == NULL)
		return false;
	if (sift_proj_sort_sparse(part) || !(part->flags & SIFT_PART_FLAG_DV_SETTLED))
		return true;
	link = (SiftProjLink) {.src_dv_gen = old->link.src_dv_gen,.src_ndead = old->link.src_ndead};
	return sift_proj_dv_unchanged(part, &link);
}

static void
proj_hash_options(Relation index, StringInfo spec)
{
	appendStringInfo(spec, " %d", proj_include_all(index));
}

const SiftDerivedOps sift_proj_derived_ops = {
	.kind = SIFT_AM_PROJ,
	.options = proj_options,
	.ordered = true,
	.include = true,
	.parallel = true,
	.validate = proj_validate,
	.prepare = proj_prepare,
	.build_part = proj_build_part,
	.reuse_part = proj_reuse_part,
	.hash_options = proj_hash_options
};

Datum
sift_proj_handler(PG_FUNCTION_ARGS)
{
	PG_RETURN_POINTER(sift_derived_routine(&sift_proj_derived_ops));
}
