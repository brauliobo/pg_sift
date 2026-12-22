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
#include "col/f2/compact/lineage.h"
#include "col/f2/derived/proj.h"
#include "col/f2/part/format.h"
#include "col/f2/proj/overlay.h"
#include "col/f2/store/schema.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "table/f2/col_delta/col_delta.h"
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
	return sift_derived_parse_options(opts, validate, proj_relopt_kind, sizeof(SiftProjOptions), proj_relopt_tab, lengthof(proj_relopt_tab));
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

typedef struct ProjRun
{
	SiftSpool  *spool;
	uint64		nrows;
	uint64		pos;
	uint64		tid;
	uint8		key[SIFT_BOUND_BYTES];
	SiftCell   *cells;
	char	  **str_buf;
	Size	   *str_cap;
} ProjRun;

typedef struct ProjWriter
{
	Relation    index;
	const SiftProjPartSpec *layout;
	SiftDerivedBuild *build;
	SiftRowBuf *rows;
	const SiftPartDesc *source;

	SiftSpool  *links;
	ProjRun    *runs;
	int			nruns;
	int			runs_cap;
	bool        where_exc;
	uint64      budget;
	SiftPartRowsWriter *part_writer;
	uint64      part_gen;
} ProjWriter;

static void
proj_write_cell(SiftSpool *sp, SiftCellKind kind, const SiftCell *cell)
{
	uint8		hdr = (cell->isnull ? 1 : 0) | (cell->tag << 1);

	sift_spool_write(sp, &hdr, sizeof(hdr));
	if (cell->tag != 0)
	{
		uint32		xplen = cell->xp != NULL ? cell->xplen : 0;

		sift_spool_write(sp, &xplen, sizeof(xplen));
		if (xplen > 0)
			sift_spool_write(sp, cell->xp, xplen);
		return;
	}
	if (cell->isnull)
		return;
	if (kind == SIFT_CELL_INT)
		sift_spool_write(sp, &cell->i, sizeof(cell->i));
	else if (kind == SIFT_CELL_F8)
		sift_spool_write(sp, &cell->f, sizeof(cell->f));
	else if (kind == SIFT_CELL_STR)
	{
		sift_spool_write(sp, &cell->slen, sizeof(cell->slen));
		if (cell->slen > 0 && cell->s != NULL)
			sift_spool_write(sp, cell->s, cell->slen);
	}
}

static void
proj_spill_run(ProjWriter *w)
{
	const SiftPartSpec *spec = &w->layout->spec;
	SiftSpool  *sp = sift_spool_budget(0);
	uint32		n = (uint32) w->rows->n;

	sift_rowbuf_sort(w->rows, spec);
	for (uint32 r = 0; r < n; r++)
	{
		sift_spool_write(sp, &w->rows->tid[r], sizeof(uint64));
		sift_spool_write(sp, w->rows->keys[r], SIFT_BOUND_BYTES);
		for (int c = 0; c < spec->ncols; c++)
		{
			SiftCell	cell = sift_rowbuf_cell(w->rows, c, (int) r);

			proj_write_cell(sp, spec->kinds[c], &cell);
		}
	}
	if (w->nruns == w->runs_cap)
	{
		w->runs_cap = w->runs_cap == 0 ? 8 : w->runs_cap * 2;
		w->runs = w->runs == NULL
			? palloc_array(ProjRun, w->runs_cap)
			: repalloc_array(w->runs, ProjRun, w->runs_cap);
	}
	w->runs[w->nruns++] = (ProjRun) {.spool = sp,.nrows = n,.pos = 0};
	sift_rowbuf_free(w->rows);
	w->rows = sift_rowbuf_new(spec);
	sift_mem_release_os(w->budget);
}

static void
proj_run_ensure_buf(ProjRun *run, int c, uint32 len)
{
	if (run->str_cap[c] < len)
	{
		run->str_cap[c] = Max((Size) len, 64);
		run->str_buf[c] = run->str_buf[c] == NULL
			? palloc(run->str_cap[c])
			: repalloc(run->str_buf[c], run->str_cap[c]);
	}
}

static const char *
proj_run_read_bytes(ProjRun *run, int c, uint32 *len_out, const char *empty)
{
	uint32		len;

	sift_spool_read(run->spool, &len, sizeof(len));
	*len_out = len;
	if (len == 0)
		return empty;
	proj_run_ensure_buf(run, c, len);
	sift_spool_read(run->spool, run->str_buf[c], len);
	return run->str_buf[c];
}

static bool
proj_run_read_row(ProjRun *run, const SiftPartSpec *spec)
{
	if (run->pos >= run->nrows)
		return false;
	sift_spool_read(run->spool, &run->tid, sizeof(uint64));
	sift_spool_read(run->spool, run->key, SIFT_BOUND_BYTES);
	for (int c = 0; c < spec->ncols; c++)
	{
		SiftCell   *cell = &run->cells[c];
		uint8		hdr;

		*cell = (SiftCell) {0};
		sift_spool_read(run->spool, &hdr, sizeof(hdr));
		cell->isnull = (hdr & 1) != 0;
		cell->tag = hdr >> 1;
		if (cell->tag != 0)
			cell->xp = proj_run_read_bytes(run, c, &cell->xplen, NULL);
		else if (!cell->isnull)
		{
			if (spec->kinds[c] == SIFT_CELL_INT)
				sift_spool_read(run->spool, &cell->i, sizeof(cell->i));
			else if (spec->kinds[c] == SIFT_CELL_F8)
				sift_spool_read(run->spool, &cell->f, sizeof(cell->f));
			else if (spec->kinds[c] == SIFT_CELL_STR)
				cell->s = proj_run_read_bytes(run, c, &cell->slen, "");
		}
	}
	run->pos++;
	return true;
}

static void
proj_run_close(ProjRun *run, int ncols)
{
	for (int c = 0; c < ncols; c++)
		if (run->str_buf != NULL && run->str_buf[c] != NULL)
		{
			pfree(run->str_buf[c]);
			run->str_buf[c] = NULL;
		}
	if (run->spool != NULL)
	{
		sift_spool_close(run->spool);
		run->spool = NULL;
	}
}

static int
proj_run_cmp(const ProjRun *a, const ProjRun *b)
{
	int			cmp = memcmp(a->key, b->key, SIFT_BOUND_BYTES);

	if (cmp != 0)
		return cmp;
	if (a->tid < b->tid)
		return -1;
	if (a->tid > b->tid)
		return 1;
	return 0;
}

static void
proj_heap_sift_down(const ProjRun *runs, int *heap, int n, int i)
{
	for (;;)
	{
		int			l = 2 * i + 1;
		int			r = l + 1;
		int			best = i;

		if (l < n && proj_run_cmp(&runs[heap[l]], &runs[heap[best]]) < 0)
			best = l;
		if (r < n && proj_run_cmp(&runs[heap[r]], &runs[heap[best]]) < 0)
			best = r;
		if (best == i)
			break;
		{
			int			tmp = heap[i];

			heap[i] = heap[best];
			heap[best] = tmp;
		}
		i = best;
	}
}

static void flush_rows(ProjWriter *w);

static void
proj_merge_runs(ProjWriter *w)
{
	const SiftPartSpec *spec = &w->layout->spec;
	int			ncols = Max(spec->ncols, 1);
	int		   *heap = palloc_array(int, w->nruns);
	SiftCell   *all_cells = palloc_array(SiftCell, (Size) w->nruns * ncols);
	char	  **all_str = palloc0_array(char *, (Size) w->nruns * ncols);
	Size	   *all_cap = palloc0_array(Size, (Size) w->nruns * ncols);
	int			hlen = 0;

	for (int i = 0; i < w->nruns; i++)
	{
		w->runs[i].cells = all_cells + (Size) i * ncols;
		w->runs[i].str_buf = all_str + (Size) i * ncols;
		w->runs[i].str_cap = all_cap + (Size) i * ncols;
		sift_spool_rewind(w->runs[i].spool);
		if (proj_run_read_row(&w->runs[i], spec))
			heap[hlen++] = i;
		else
			proj_run_close(&w->runs[i], spec->ncols);
	}
	for (int i = hlen / 2 - 1; i >= 0; i--)
		proj_heap_sift_down(w->runs, heap, hlen, i);
	while (hlen > 0)
	{
		int			idx = heap[0];
		ProjRun    *run = &w->runs[idx];

		if (w->rows->n > 0 && w->rows->mem_bytes >= w->budget)
			flush_rows(w);
		sift_rowbuf_add(w->rows, run->tid, FrozenTransactionId, 0, 0, run->key, run->cells, NULL);
		if (!proj_run_read_row(run, spec))
		{
			proj_run_close(run, spec->ncols);
			heap[0] = heap[--hlen];
		}
		if (hlen > 0)
			proj_heap_sift_down(w->runs, heap, hlen, 0);
	}
	pfree(heap);
	for (int i = 0; i < w->nruns; i++)
		proj_run_close(&w->runs[i], spec->ncols);
	pfree(all_cap);
	pfree(all_str);
	pfree(all_cells);
	pfree(w->runs);
	w->runs = NULL;
	w->nruns = 0;
	w->runs_cap = 0;
}

static void
flush_rows(ProjWriter *w)
{
	const SiftPartSpec *spec = &w->layout->spec;
	MemoryContext write_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift projection write");
	MemoryContext old = MemoryContextSwitchTo(write_cx);
	SiftCompressTier tier = w->source->level >= SIFT_MAX_PART_LEVEL ? SIFT_TIER_COLD_L2 : SIFT_TIER_WARM_L1;
	SiftColIn   in[SIFT_PROJ_LAYOUT_MAX];
	SiftRows    rows;

	if (w->part_writer == NULL)
	{
		MemoryContext outer = MemoryContextSwitchTo(old);

		w->part_gen = sift_manifest_new_gen(w->index, 1);
		w->part_writer = sift_part_rows_writer_open(w->index, SIFT_PROJ_PART_ID, w->part_gen, w->source->level, tier);
		MemoryContextSwitchTo(outer);
	}
	sift_rowbuf_sort(w->rows, spec);
	(void) sift_rowbuf_cluster(w->rows, spec, tier);
	rows = sift_rowbuf_rows(w->rows, in, spec);
	rows.bulk_tail = true;
	sift_part_rows_writer_append(w->part_writer, &rows);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(write_cx);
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
			proj_spill_run(&w);
		sift_row_key(&layout->spec, cells, rb->tid[r], key);
		sift_rowbuf_add(w.rows, rb->tid[r], FrozenTransactionId, 0, 0, key, cells, NULL);
	}
	sift_proj_cursor_close(cursor);
	if (want != NULL)
		pfree(want);
	if (w.nruns > 0)
	{
		if (w.rows->n > 0)
			proj_spill_run(&w);
		proj_merge_runs(&w);
	}
	if (w.rows->n > 0)
		flush_rows(&w);
	if (w.part_writer != NULL)
	{
		SiftDerivedRecord record = {.link = {.src_gen = w.source->part_gen,.derived_gen = w.part_gen,
			.src_dv_gen = w.source->dv_blk != InvalidBlockNumber ? w.source->dv_gen : 0,.src_ndead = w.source->ndead}};

		record.part = sift_part_rows_writer_close(w.part_writer);
		w.part_writer = NULL;
		sift_uncommitted_guard_track_part(&w.build->guard, &record.part, SIFT_PROJ_PART_ID);
		sift_spool_write(w.links, &record, sizeof(record));
	}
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
	uint64      att_bloom;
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
	p->att_bloom = 0;
	for (int i = 0; i < p->layout.nlay; i++)
	{
		int			att = base->store->leaf_attno[p->layout.lay[i].leaf];

		if (base->rel != heap && att > 0)
			att = base->rel->rd_index->indkey.values[att - 1];
		if (att > 0)
			p->att_bloom |= sift_cd_att_bit((AttrNumber) att);
	}
	return p;
}

static uint64
proj_col_delta_bloom(const void *spec)
{
	return ((const ProjBuildSpec *) spec)->att_bloom;
}

static void
proj_build_part(Relation heap, Relation index, const SiftDerivedBase *base, const void *spec,
				const SiftDerivedSourcePart *source, SiftDerivedBuild *build)
{
	const ProjBuildSpec *p = spec;

	proj_write_part(heap, index, base, &p->spec, &p->layout, &source->part, source->part_id, build);
}

static int
proj_carried_cmp(const void *a, const void *b)
{
	const SiftDerivedRecord *x = a;
	const SiftDerivedRecord *y = b;

	return (x->link.derived_gen > y->link.derived_gen) - (x->link.derived_gen < y->link.derived_gen);
}

static bool
proj_merge_part(Relation heap, Relation index, const SiftDerivedBase *base, const void *opaque,
				const SiftDerivedSourcePart *src, const SiftDerivedLedger *previous, SiftDerivedBuild *build)
{
	const SiftPartDesc *desc = &src->part;
	SiftPart   *part;
	SiftCompactLineageView lin;
	SiftDerivedRecord *carried = NULL;
	int			ncarried = 0;

	if (previous == NULL || previous->n == 0 || src->patched ||
		desc->dv_blk != InvalidBlockNumber || desc->ndead != 0 || desc->col_delta_nblocks != 0)
		return false;
	part = sift_part_open_desc(base->rel, desc, src->part_id);
	if (!sift_compact_lineage_read_for_ledger(base->rel, part, previous, &lin))
		return false;
	if (!(lin.hdr.flags & SIFT_CLNG_WHOLE_PARTS) ||
		lin.hdr.nsources == 0 || lin.hdr.out_nrows != desc->nrows)
		return false;
	if ((lin.hdr.flags & SIFT_CLNG_DELTA_FOLDED) != 0)
	{
		const uint64 proj_bloom = proj_col_delta_bloom(opaque);

		if (proj_bloom == 0 || lin.hdr.folded_att_bloom == 0 || (lin.hdr.folded_att_bloom & proj_bloom) != 0)
			return false;
	}
	for (uint32 i = 0; i < lin.hdr.nsources; i++)
	{
		const SiftCompactLineageSrc *s = &lin.sources[i];
		int			pos = sift_derived_lower(previous, s->src_gen);
		SiftDerivedRecord r;
		int			found = 0;

		while (sift_derived_next_record(previous, s->src_gen, &pos, &r))
		{
			if ((r.link.flags & (SIFT_DERIVED_UNSETTLED_DV | SIFT_DERIVED_HAS_WHERE_EXC)) != 0 ||
				r.link.src_dv_gen != s->dv_gen || r.link.src_ndead != s->ndead)
			{
				if (carried != NULL)
					pfree(carried);
				return false;
			}
			found++;
			if (r.link.derived_gen == 0)
				continue;
			if (carried == NULL)
				carried = palloc_array(SiftDerivedRecord, previous->n);
			r.link.src_gen = desc->part_gen;
			r.link.src_dv_gen = 0;
			r.link.src_ndead = 0;
			r.link.flags &= ~SIFT_DERIVED_RETAINED;
			carried[ncarried++] = r;
		}
		if (found == 0)
		{
			if (carried != NULL)
				pfree(carried);
			return false;
		}
	}
	if (ncarried > 1)
	{
		qsort(carried, ncarried, sizeof(*carried), proj_carried_cmp);
		for (int i = 1; i < ncarried; i++)
			if (carried[i].link.derived_gen == carried[i - 1].link.derived_gen)
			{
				pfree(carried);
				return false;
			}
	}
	if (ncarried == 0)
		sift_derived_append_carried(build, &(SiftDerivedRecord) {.link = {.src_gen = desc->part_gen}});
	else
		for (int i = 0; i < ncarried; i++)
			sift_derived_append_carried(build, &carried[i]);
	if (carried != NULL)
		pfree(carried);
	sift_derived_progress_carried(build, desc->nrows);
	return true;
}

static bool
proj_reuse_part(Relation index, const SiftDerivedSourcePart *source, const SiftDerivedRecord *old)
{
	const SiftPartDesc *part = &source->part;

	return old != NULL && !source->patched &&
		(!(part->flags & SIFT_PART_FLAG_DV_SETTLED) ||
		 sift_proj_sort_sparse(part, old->link.src_ndead));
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
	.merge_part = proj_merge_part,
	.reuse_part = proj_reuse_part,
	.hash_options = proj_hash_options,
	.col_delta_bloom = proj_col_delta_bloom,
	.relocate_tail = sift_derived_move_idle_tail
};

Datum
sift_proj_handler(PG_FUNCTION_ARGS)
{
	PG_RETURN_POINTER(sift_derived_routine(&sift_proj_derived_ops));
}
