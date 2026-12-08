/*
 * bm25/facet/facet.c - sift.facets(): the number of visible matches of a query per value of a keyword
 * index.
 *
 * The matches of the query on the search index are collected once, as count(*) sees them (visibility
 * map, heap checks of the other pages, phrase recheck), into superblock groups with a 64-byte offset
 * row per page. Every value of the keyword index is a term of its dictionary, so its count is the
 * popcount of the AND of its posting groups with those. A merge of the dictionaries visits
 * each distinct value once. PostgreSQL sorts the results within work_mem.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/table.h"
#include "access/tableam.h"
#include "catalog/index.h"
#include "catalog/pg_collation_d.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "catalog/objectaddress.h"
#include "catalog/pg_class.h"
#include "catalog/pg_index.h"
#include "executor/executor.h"
#include "funcapi.h"
#include "miscadmin.h"
#include "lib/binaryheap.h"
#include "port/pg_bitutils.h"
#include "storage/bufmgr.h"
#include "storage/predicate.h"
#include "utils/acl.h"
#include "utils/builtins.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"
#include "utils/tuplesort.h"
#include "parser/parse_oper.h"

#include "bm25/eval/eval.h"
#include "bm25/doc.h"
#include "bm25/facet/f2_facet.h"
#include "bm25/facet/rls.h"
#include "bm25/wbuf.h"
#include "bm25/segment/segment.h"
#include "core/f1/live/live.h"
#include "core/f1/store/store.h"
#include "core/quarantine/quarantine.h"
#include "core/sql/sql.h"
#include "core/cmp.h"
#include "core/memtrack.h"
#include "core/catname.h"

typedef uint64 Row[SIFT_OFFMASK_WORDS];

#define ROW_BYTES	sizeof(Row)

/* The matches of the query in one superblock */
typedef struct QSb
{
	uint32		sb;
	int64		row;			/* first row in Facets.rows */
	uint64		pages[SIFT_PAGEMASK_WORDS];
} QSb;

/* An immutable segment of the keyword index and the query's groups as it holds them */
typedef struct FacetSeg
{
	SiftSegment *seg;
	SiftDictIter *iter;
	const char *term;
	int			len;
	SiftTermInfo info;
	bool		dirty;			/* a doc was vacuumed: groups are filtered by liveness on demand */
	const sift_grp **view;		/* per QSb; NULL: no live doc there */
	bool	   *viewed;
} FacetSeg;

typedef struct Facets
{
	MemoryContext mcxt;
	MemoryContext chunkcx;		/* one SB-range chunk */
	MemoryContext tmpcx;		/* one value's cursor */
	Relation	heap;
	Relation	index;
	Relation	findex;
	QSb		   *qsb;
	int64		nqsb;
	int64		qsbcap;
	Row		   *rows;
	int64		nrows;
	int64		rowcap;
	int64		total;			/* visible matches */
	sift_grp   *grp;			/* per QSb */
	FacetSeg   *fseg;
	int			nseg;
	Size		viewbytes;
	int64		lim;
	uint32		cutoff_sb;		/* first SB left for the next chunk */
	bool		chunk_cut;
	/* phrase recheck */
	SiftVis		vis;
	IndexInfo  *iinfo;
	TupleTableSlot *slot;
	EState	   *estate;
	SiftFacetRls *rls;			/* the matches the caller's row-level security policies show; NULL: no policy */
} Facets;

static Size
facet_mem(const Facets *f)
{
	return (Size) f->qsbcap * sizeof(QSb) + (Size) f->nqsb * sizeof(sift_grp) +
		(Size) f->rowcap * ROW_BYTES + f->viewbytes;
}

static bool
facet_fits(Size bytes)
{
	return bytes / 1024 <= (Size) work_mem;
}

/* The match groups and their liveness views must fit work_mem. */
static void
facet_budget_extra(const Facets *f, Size extra)
{
	sift_budget_check(facet_mem(f) + extra, work_mem, "sift.facets", "work_mem", "facet a keyword index with fewer matching rows, or raise work_mem");
}

static void
facet_budget(const Facets *f)
{
	facet_budget_extra(f, 0);
}

/* p grown to bytes (a new array zeroed), once the budget holds it; huge allocations lift the 1 GB cap */
static void *
facet_grow(const Facets *f, void *p, Size bytes)
{
	facet_budget(f);
	/* check-memory: allow bounded by work_mem via facet_budget (chunked by SB range when exceeded) */
	return p ? repalloc_huge(p, bytes) : MemoryContextAllocExtended(f->chunkcx, bytes, MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);
}

static bool
add_page(void *arg, BlockNumber blk, const uint64 *offmask)
{
	Facets	   *f = arg;
	uint32		sb = sift_block_sb(blk),
				page = blk & (SIFT_SB_PAGES - 1);
	bool		new_sb = (f->nqsb == 0 || f->qsb[f->nqsb - 1].sb != sb);
	int64		next_qsbcap = (new_sb && f->nqsb == f->qsbcap) ? Max(64, 2 * f->qsbcap) : f->qsbcap;
	int64		next_nqsb = new_sb ? f->nqsb + 1 : f->nqsb;
	int64		next_rowcap = (f->nrows == f->rowcap) ? Max(256, 2 * f->rowcap) : f->rowcap;
	Size		next_bytes = (Size) next_qsbcap * sizeof(QSb) + (Size) next_nqsb * sizeof(sift_grp) +
							 (Size) next_rowcap * ROW_BYTES + f->viewbytes;
	QSb		   *q;

	if (!facet_fits(next_bytes) && (f->nqsb > 1 || (f->nqsb == 1 && new_sb)))
	{
		if (!new_sb)
		{
			f->nqsb--;
			f->nrows = f->qsb[f->nqsb].row;
		}
		f->cutoff_sb = sb;
		f->chunk_cut = true;
		return false;
	}
	if (new_sb)
	{
		if (f->nqsb == f->qsbcap)
		{
			f->qsbcap = next_qsbcap;
			f->qsb = facet_grow(f, f->qsb, (Size) f->qsbcap * sizeof(QSb));
		}
		f->qsb[f->nqsb++] = (QSb) {.sb = sb,.row = f->nrows};
	}
	q = &f->qsb[f->nqsb - 1];
	q->pages[page / 64] |= UINT64CONST(1) << (page % 64);
	if (f->nrows == f->rowcap)
	{
		f->rowcap = next_rowcap;
		f->rows = facet_grow(f, f->rows, (Size) f->rowcap * ROW_BYTES);
	}
	memcpy(f->rows[f->nrows++], offmask, ROW_BYTES);
	return true;
}

/* The matches of a page that pass the policies, or all of them where there is none */
static bool
queue_page(void *arg, BlockNumber blk, const uint64 *offmask)
{
	Facets	   *f = arg;

	return sift_facet_rls_page(f->rls, blk, offmask);
}

/* Visibility and the indexed text of a candidate, for the plan's phrase recheck */
static bool
facet_verify(void *arg, ItemPointer tid, bool want_doc, text **doc)
{
	Facets	   *f = arg;
	Datum		values[INDEX_MAX_KEYS];
	bool		isnull[INDEX_MAX_KEYS];

	if (!sift_vis_fetch(&f->vis, tid, f->slot))
		return false;
	if (!want_doc)
		return true;
	ResetPerTupleExprContext(f->estate);
	GetPerTupleExprContext(f->estate)->ecxt_scantuple = f->slot;
	FormIndexDatum(f->iinfo, f->slot, f->estate, values, isnull);
	*doc = sift_bm25_assemble_doc(f->index, values, isnull, CurrentMemoryContext);
	return *doc != NULL;
}

typedef struct FacetRange
{
	uint32		lo;
	uint32		hi;
	bool		given;
} FacetRange;

static bool
next_facet_range(void *arg, uint32 *lo, uint32 *hi)
{
	FacetRange *r = arg;

	if (r->given)
		return false;
	r->given = true;
	*lo = r->lo;
	*hi = r->hi;
	return true;
}

static int64
count_rows_total(const Facets *f)
{
	int64		n = 0;

	for (int64 r = 0; r < f->nrows; r++)
		for (int w = 0; w < SIFT_OFFMASK_WORDS; w++)
			n += sift_pc64(f->rows[r][w]);
	return n;
}

static void
trim_chunk(Facets *f, int64 keep_qsb)
{
	Assert(keep_qsb >= 1 && keep_qsb < f->nqsb);
	f->cutoff_sb = f->qsb[keep_qsb].sb;
	f->chunk_cut = true;
	f->nrows = f->qsb[keep_qsb].row;
	f->nqsb = keep_qsb;
	f->total = count_rows_total(f);
}

static void
collect_matches(Facets *f, const char *query, int len, uint32 lo_sb, uint32 hi_sb)
{
	MemoryContext collectcx = sift_mem_allocset_create(f->chunkcx, "sift facet collect");
	MemoryContext old = MemoryContextSwitchTo(collectcx);
	SiftIndexState *st = sift_state_open(f->index, collectcx);
	SiftQuery  *q = sift_state_query(st, query, len);
	SiftPlan   *plan = sift_plan_bind(st, &q, 1, 0);
	Snapshot	snapshot = GetActiveSnapshot();
	FacetRange	fr = {.lo = lo_sb, .hi = hi_sb};

	PredicateLockRelation(f->heap, snapshot);
	f->estate = CreateExecutorState();
	f->iinfo = BuildIndexInfo(f->index);
	f->slot = table_slot_create(f->heap, NULL);
	sift_vis_begin(&f->vis, f->heap, snapshot, f->index, sift_plan_dir_version(plan));
	f->rls = sift_facet_rls_begin(f->heap, snapshot, collectcx, add_page, f);
	f->total = sift_eval_pages_ranges(plan, &f->vis, facet_verify, f, f->rls ? queue_page : add_page, f,
									  next_facet_range, &fr);
	if (f->rls)
		f->total = sift_facet_rls_finish(f->rls);
	if (f->chunk_cut)
		f->total = count_rows_total(f);
	sift_vis_end(&f->vis);
	sift_state_close(st);
	ExecDropSingleTupleTableSlot(f->slot);
	FreeExecutorState(f->estate);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(collectcx);

	f->grp = facet_grow(f, NULL, (Size) Max(f->nqsb, 1) * sizeof(sift_grp));
	for (int64 i = 0; i < f->nqsb; i++)
	{
		f->grp[i] = (sift_grp) {.gid = f->qsb[i].sb,.w = ROW_BYTES,.off = (const uint8 *) f->rows[f->qsb[i].row]};
		memcpy(f->grp[i].pages, f->qsb[i].pages, sizeof(f->grp[i].pages));
	}
}

/* First QSb at or after lo whose superblock is at least sb */
static int64
q_lower(const Facets *f, int64 lo, uint32 sb)
{
	int64		hi = f->nqsb;

	SIFT_BISECT(int64, mid, lo, hi, f->qsb[mid].sb < sb);
	return lo;
}

/* Is the document at key in the group (offset rows of ROW_BYTES) */
static bool
grp_has(const sift_grp *g, SiftKey key)
{
	uint32		page = sift_key_block(key) & (SIFT_SB_PAGES - 1),
				off = (key & 0xFFFF) - 1,
				row = 0;
	const uint64 *r;

	if (!(g->pages[page / 64] >> (page % 64) & 1))
		return false;
	for (int w = 0; w < page / 64; w++)
		row += sift_pc64(g->pages[w]);
	row += sift_pc64(g->pages[page / 64] & ((UINT64CONST(1) << (page % 64)) - 1));
	r = (const uint64 *) (g->off + (size_t) row * ROW_BYTES);
	return r[off / 64] >> (off % 64) & 1;
}

/* The query's group i restricted to the docs of seg that are live, its rows charged to the views; NULL when it has none there (or > work_mem when need_out != NULL) */
static const sift_grp *
live_group(Facets *f, SiftSegment *seg, int64 i, Size *need_out)
{
	const QSb  *q = &f->qsb[i];
	SiftDocChunk dc;
	Row			kept[SIFT_SB_PAGES];
	sift_grp   *g;
	uint64		pages[SIFT_PAGEMASK_WORDS] = {0};
	int			n = 0,
				idx = 0;
	Size		need;

	if (need_out)
		*need_out = 0;
	if (!sift_seg_docs(seg, q->sb, &dc))
		return NULL;
	if (!dc.dirty)
		return &f->grp[i];
	for (int wd = 0; wd < SIFT_PAGEMASK_WORDS; wd++)
		for (uint64 m = q->pages[wd]; m; m &= m - 1, idx++)
		{
			int			page = wd * 64 + pg_rightmost_one_pos64(m);
			uint64		live[SIFT_OFFMASK_WORDS];
			uint64		any = 0;

			sift_seg_page_live(seg, &dc, page, live);
			for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
				any |= kept[n][k] = f->rows[q->row + idx][k] & live[k];
			if (any)
			{
				pages[wd] |= UINT64CONST(1) << (page % 64);
				n++;
			}
		}
	sift_sr_release(&seg->sr);
	if (n == 0)
		return NULL;
	need = sizeof(sift_grp) + (Size) n * ROW_BYTES;
	if (need_out != NULL && !facet_fits(facet_mem(f) + need))
	{
		*need_out = need;
		return NULL;
	}
	f->viewbytes += need;
	facet_budget(f);
	g = MemoryContextAlloc(f->chunkcx, need);
	*g = (sift_grp) {.gid = q->sb,.w = ROW_BYTES,.off = memcpy(g + 1, kept, (Size) n * ROW_BYTES)};
	memcpy(g->pages, pages, sizeof(pages));
	return g;
}

/* Segment fs gives back its view of group i: the view of a chunk with no vacuumed doc is the query's group itself, neither its own nor charged */
static void
facet_view_free(Facets *f, FacetSeg *fs, int64 i)
{
	const sift_grp *g = fs->view[i];
	int			n = 0;

	if (g != NULL && g != &f->grp[i])
	{
		for (int w = 0; w < SIFT_PAGEMASK_WORDS; w++)
			n += sift_pc64(g->pages[w]);
		f->viewbytes -= sizeof(sift_grp) + (Size) n * ROW_BYTES;
		pfree(unconstify(sift_grp *, g));
	}
	fs->view[i] = NULL;
	fs->viewed[i] = false;
}

static const sift_grp *
seg_view(Facets *f, FacetSeg *fs, int64 i)
{
	if (!fs->dirty)
		return &f->grp[i];
	if (!fs->viewed[i])
	{
		fs->view[i] = live_group(f, fs->seg, i, NULL);
		fs->viewed[i] = true;
	}
	return fs->view[i];
}

static void
count_wbuf(Facets *f, const SiftSegEntry *entry, Tuplesortstate *sort)
{
	SiftWbufReader *r = sift_wbuf_open(f->findex, entry, f->chunkcx, NULL, NULL);
	SiftWbufDoc	doc;

	while (sift_wbuf_next(r, &doc))
	{
		SiftKey		key = sift_key_from_tid(&doc.tid);
		uint32		sb = sift_block_sb(sift_key_block(key));
		int64		i;
		text	   *term;

		CHECK_FOR_INTERRUPTS();
		if (doc.deleted || doc.nterms == 0)
			continue;
		i = q_lower(f, 0, sb);
		if (i == f->nqsb || f->qsb[i].sb != sb || !grp_has(&f->grp[i], key))
			continue;
		Assert(doc.nterms == 1);
		term = cstring_to_text_with_len(doc.terms, doc.len[0]);
		tuplesort_putdatum(sort, PointerGetDatum(term), false);
		pfree(term);
	}
	sift_wbuf_close(r);
}

static bool
facet_next(FacetSeg *fs)
{
	bool		more = sift_dict_iter_next(fs->iter, &fs->term, &fs->len, &fs->info);

	sift_sr_release(&fs->seg->sr);
	return more;
}

static int
facet_first(Datum a, Datum b, void *arg)
{
	const FacetSeg *x = (const FacetSeg *) DatumGetPointer(a),
			   *y = (const FacetSeg *) DatumGetPointer(b);

	return sift_term_cmp(y->term, y->len, x->term, x->len);
}

static int
count_dirty_segs(const SiftIndexState *st)
{
	int			n = 0;

	for (int i = 0; i < st->dir->nsegs; i++)
		if (st->dir->segs[i].kind == SIFT_SEG_IMMUTABLE && (st->dir->segs[i].flags & SIFT_SEG_DIRTY))
			n++;
	return n;
}

/* Open immutable segments and size dirty views to fit work_mem, trimming the chunk to fewer SBs if needed */
static void
prepare_fsegs(Facets *f, SiftIndexState *st)
{
	int			n_dirty = count_dirty_segs(st);
	Size		ptr_per_qsb = (Size) n_dirty * (sizeof(sift_grp *) + 1);
	Size		worst_views;

	if (n_dirty > 0 && f->nqsb > 1)
	{
		Size		fixed = (Size) f->qsbcap * sizeof(QSb) + (Size) f->rowcap * ROW_BYTES;
		Size		budget = (Size) work_mem * 1024;

		if (!facet_fits(fixed + (Size) f->nqsb * (sizeof(sift_grp) + ptr_per_qsb)))
		{
			int64		keep = budget > fixed ? (int64) ((budget - fixed) / (sizeof(sift_grp) + ptr_per_qsb)) : 0;

			if (keep >= 1 && keep < f->nqsb)
				trim_chunk(f, keep);
		}
	}
	f->fseg = MemoryContextAllocZero(f->chunkcx, Max(st->dir->nsegs, 1) * sizeof(FacetSeg));
	for (int i = 0; i < st->dir->nsegs; i++)
	{
		const SiftSegEntry *entry = &st->dir->segs[i];
		FacetSeg   *fs;

		if (entry->kind != SIFT_SEG_IMMUTABLE)
			continue;
		fs = &f->fseg[f->nseg++];
		fs->seg = sift_seg_open(f->findex, entry, f->chunkcx);
		fs->dirty = (entry->flags & SIFT_SEG_DIRTY) != 0;
		if (fs->dirty)
		{
			f->viewbytes += (Size) f->nqsb * (sizeof(sift_grp *) + 1);
			fs->view = facet_grow(f, NULL, (Size) f->nqsb * sizeof(sift_grp *));
			fs->viewed = facet_grow(f, NULL, (Size) f->nqsb);
		}
	}
	worst_views = (Size) n_dirty * ((Size) f->nqsb * sizeof(sift_grp) + (Size) f->nrows * ROW_BYTES);
	if (n_dirty > 0 && f->nqsb > 1 && !facet_fits(facet_mem(f) + worst_views))
	{
		for (int64 i = 0; i < f->nqsb; i++)
		{
			for (int s = 0; s < f->nseg; s++)
			{
				FacetSeg   *fs = &f->fseg[s];
				Size		need = 0;

				if (!fs->dirty)
					continue;
				fs->view[i] = live_group(f, fs->seg, i, &need);
				if (need > 0)
				{
					if (i == 0)
						facet_budget_extra(f, need);
					for (int p = 0; p < s; p++)
						if (f->fseg[p].dirty)
							facet_view_free(f, &f->fseg[p], i);
					f->viewbytes -= (Size) n_dirty * (f->nqsb - i) * (sizeof(sift_grp *) + 1);
					trim_chunk(f, i);
					return;
				}
				fs->viewed[i] = true;
			}
		}
	}
}

static void
open_streams(Facets *f, SiftIndexState *st, binaryheap *heap, Tuplesortstate *wbuf)
{
	for (int i = 0; i < st->dir->nsegs; i++)
	{
		const SiftSegEntry *entry = &st->dir->segs[i];

		if (entry->kind != SIFT_SEG_IMMUTABLE)
			count_wbuf(f, entry, wbuf);
	}
	for (int i = 0; i < f->nseg; i++)
	{
		FacetSeg   *fs = &f->fseg[i];

		fs->iter = sift_dict_iter(fs->seg->dict, NULL, 0, f->chunkcx);
		if (facet_next(fs))
			binaryheap_add_unordered(heap, PointerGetDatum(fs));
	}
	binaryheap_build(heap);
	tuplesort_performsort(wbuf);
}

/* The matches among the docs of a term kept inline in the dictionary */
static int64
count_inline(Facets *f, FacetSeg *fs, const SiftTermInfo *info)
{
	int64		n = 0;

	for (uint32 k = 0; k < info->df; k++)
	{
		SiftKey		key = info->inline_keys[k];
		uint32		sb = sift_block_sb(sift_key_block(key));
		int64		i = q_lower(f, 0, sb);
		const sift_grp *g;

		if (i < f->nqsb && f->qsb[i].sb == sb && (g = seg_view(f, fs, i)) != NULL && grp_has(g, key))
			n++;
	}
	return n;
}

/* The matches among the postings of a term: its groups against the query's, leapfrogging both */
static int64
count_postings(Facets *f, FacetSeg *fs, const SiftTermInfo *info)
{
	SiftPostingCursor *pc = sift_post_open(&fs->seg->sr, info, f->tmpcx);
	sift_cur   *cur = sift_post_cursor(pc);
	int64		n = 0,
				i = 0;

	while (i < f->nqsb)
	{
		const sift_grp *g = sift_seek(cur, f->qsb[i].sb);
		const sift_grp *q;

		CHECK_FOR_INTERRUPTS();
		if (g == NULL)
			break;
		i = q_lower(f, i, g->gid);
		if (i < f->nqsb && f->qsb[i].sb == g->gid)
		{
			if ((q = seg_view(f, fs, i)) != NULL)
				n += sift_grp_and_count(q, g);
			i++;
		}
	}
	sift_sr_release(&fs->seg->sr);
	MemoryContextReset(f->tmpcx);
	return n;
}

static text *
wbuf_next(Tuplesortstate *sort)
{
	Datum		value;
	bool		isnull;

	return tuplesort_getdatum(sort, true, true, &value, &isnull, NULL) ? DatumGetTextP(value) : NULL;
}

static void
put_result(Tuplesortstate *sort, TupleTableSlot *slot, const char *term, int len, int64 count)
{
	text	   *value = term ? cstring_to_text_with_len(term, len) : NULL;

	slot->tts_values[0] = PointerGetDatum(value);
	slot->tts_values[1] = Int64GetDatum(count);
	slot->tts_isnull[0] = term == NULL;
	slot->tts_isnull[1] = false;
	ExecStoreVirtualTuple(slot);
	tuplesort_puttupleslot(sort, slot);
	ExecClearTuple(slot);
	if (value)
		pfree(value);
}

/* Total dictionary terms across immutable segments, stopping once it exceeds cap. */
static uint64
findex_dict_terms(const Facets *f, const SiftIndexState *st, uint64 cap)
{
	uint64		n = 0;

	for (int i = 0; i < st->dir->nsegs; i++)
		if (st->dir->segs[i].kind == SIFT_SEG_IMMUTABLE)
		{
			SiftSegHeaderData *h = sift_seg_read_header(f->findex, &st->dir->segs[i]);

			n += h->nterms;
			pfree(h);
			if (n > cap)
				break;
		}
	return n;
}

/* Selective fast path: when matching rows are few compared to the keyword
 * dictionary, fetch those heap rows directly and analyze their facet values
 * instead of walking the entire dictionary and all posting blobs.
 */
static void
count_forward(Facets *f, SiftIndexState *st, Tuplesortstate *out, TupleTableSlot *slot, bool nulls)
{
	Snapshot	snapshot = GetActiveSnapshot();
	EState	   *estate = CreateExecutorState();
	IndexInfo  *fiinfo = BuildIndexInfo(f->findex);
	TupleTableSlot *hslot = table_slot_create(f->heap, NULL);
	Tuplesortstate *vals = tuplesort_begin_datum(TEXTOID, TextLessOperator, C_COLLATION_OID, false,
												 work_mem, NULL, TUPLESORT_NONE);
	SiftVis		vis;
	int64		counted = 0;
	text	   *cur;

	sift_vis_begin(&vis, f->heap, snapshot, NULL, 0);
	for (int64 qi = 0; qi < f->nqsb; qi++)
	{
		const QSb  *q = &f->qsb[qi];
		int			idx = 0;

		for (int wd = 0; wd < SIFT_PAGEMASK_WORDS; wd++)
			for (uint64 pm = q->pages[wd]; pm; pm &= pm - 1, idx++)
			{
				BlockNumber blk = (BlockNumber) ((uint64) q->sb * SIFT_SB_PAGES + wd * 64 + pg_rightmost_one_pos64(pm));
				const uint64 *offmask = f->rows[q->row + idx];

				for (int w = 0; w < SIFT_OFFMASK_WORDS; w++)
					for (uint64 om = offmask[w]; om; om &= om - 1)
					{
						ItemPointerData tid;
						MemoryContext old;
						text	   *doc;
						SiftTermFreq *terms;
						uint32		dl;
						int			nterms;

						CHECK_FOR_INTERRUPTS();
						ItemPointerSet(&tid, blk, (OffsetNumber) (w * 64 + pg_rightmost_one_pos64(om) + 1));
						if (!sift_vis_fetch(&vis, &tid, hslot))
							continue;
						old = MemoryContextSwitchTo(f->tmpcx);
						ResetPerTupleExprContext(estate);
						doc = sift_bm25_slot_doc(f->heap, f->findex, fiinfo, hslot, estate);
						if (doc != NULL)
						{
							nterms = sift_analyze_doc(st->analyzer, VARDATA_ANY(doc), VARSIZE_ANY_EXHDR(doc), &terms, &dl);
							if (nterms > 0)
							{
								text	   *term = cstring_to_text_with_len(terms[0].term, terms[0].len);

								Assert(nterms == 1);
								tuplesort_putdatum(vals, PointerGetDatum(term), false);
							}
						}
						MemoryContextSwitchTo(old);
						MemoryContextReset(f->tmpcx);
					}
			}
	}
	sift_vis_end(&vis);
	ExecDropSingleTupleTableSlot(hslot);
	FreeExecutorState(estate);
	tuplesort_performsort(vals);
	cur = wbuf_next(vals);
	while (cur != NULL)
	{
		char		term[SIFT_MAX_TERM_BYTES];
		int			len = VARSIZE_ANY_EXHDR(cur);
		int64		n = 0;

		Assert(len <= SIFT_MAX_TERM_BYTES);
		memcpy(term, VARDATA_ANY(cur), len);
		while (cur != NULL && sift_term_cmp(term, len, VARDATA_ANY(cur), VARSIZE_ANY_EXHDR(cur)) == 0)
		{
			pfree(cur);
			cur = wbuf_next(vals);
			n++;
			CHECK_FOR_INTERRUPTS();
		}
		counted += n;
		put_result(out, slot, term, len, n);
	}
	if (nulls && f->total > counted)
		put_result(out, slot, NULL, 0, f->total - counted);
	tuplesort_end(vals);
}

static void
count_dict(Facets *f, SiftIndexState *st, Tuplesortstate *out, TupleTableSlot *slot, bool nulls)
{
	binaryheap *heap;
	Tuplesortstate *wbuf;
	text	   *wb;
	int64		counted = 0;

	heap = binaryheap_allocate(st->dir->nsegs, facet_first, NULL);
	wbuf = tuplesort_begin_datum(TEXTOID, TextLessOperator, C_COLLATION_OID, false,
								 work_mem, NULL, TUPLESORT_NONE);

	open_streams(f, st, heap, wbuf);
	wb = wbuf_next(wbuf);
	while (!binaryheap_empty(heap) || wb)
	{
		FacetSeg   *fs = binaryheap_empty(heap) ? NULL : (FacetSeg *) DatumGetPointer(binaryheap_first(heap));
		char		term[SIFT_MAX_TERM_BYTES];
		int			len;
		int64		n = 0;

		CHECK_FOR_INTERRUPTS();
		if (wb && (!fs || sift_term_cmp(VARDATA_ANY(wb), VARSIZE_ANY_EXHDR(wb), fs->term, fs->len) < 0))
			len = VARSIZE_ANY_EXHDR(wb), memcpy(term, VARDATA_ANY(wb), len);
		else
			len = fs->len, memcpy(term, fs->term, len);
		while (wb && sift_term_cmp(term, len, VARDATA_ANY(wb), VARSIZE_ANY_EXHDR(wb)) == 0)
		{
			pfree(wb);
			wb = wbuf_next(wbuf);
			n++;
			CHECK_FOR_INTERRUPTS();
		}
		while (fs && sift_term_cmp(term, len, fs->term, fs->len) == 0)
		{
			n += (fs->info.flags & SIFT_TERM_INLINE) ? count_inline(f, fs, &fs->info) : count_postings(f, fs, &fs->info);
			if (facet_next(fs))
				binaryheap_replace_first(heap, PointerGetDatum(fs));
			else
				binaryheap_remove_first(heap);
			fs = binaryheap_empty(heap) ? NULL : (FacetSeg *) DatumGetPointer(binaryheap_first(heap));
		}
		if (n > 0)
		{
			counted += n;
			put_result(out, slot, term, len, n);
		}
	}
	if (nulls && f->total > counted)
		put_result(out, slot, NULL, 0, f->total - counted);
	binaryheap_free(heap);
	tuplesort_end(wbuf);
}

static Relation
open_index(Oid oid)
{
	Relation	index = index_open(sift_rel_must_exist(oid), AccessShareLock);

	if (index->rd_rel->relam != sift_catalog()->am || index->rd_rel->relkind != RELKIND_INDEX)
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is not a sift index", RelationGetRelationName(index))));
	if (!index->rd_index->indisvalid)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("index \"%s\" is not valid", RelationGetRelationName(index)),
						errhint("Wait for its CREATE INDEX CONCURRENTLY to finish, or REINDEX it.")));
	return index;
}

static void
check_indexes(Facets *f)
{
	if (f->findex->rd_index->indrelid != f->index->rd_index->indrelid)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("indexes \"%s\" and \"%s\" are on different tables",
						RelationGetRelationName(f->index), RelationGetRelationName(f->findex)),
						errhint("Create the keyword index on the table of the main index.")));
	if (sift_index_options(f->findex)->analyzer != SIFT_ANALYZER_KEYWORD)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("index \"%s\" is not a keyword index", RelationGetRelationName(f->findex)),
						errhint("Create it with WITH (analyzer = keyword).")));
	if (!heap_attisnull(f->findex->rd_indextuple, Anum_pg_index_indpred, NULL))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("index \"%s\" is a partial index", RelationGetRelationName(f->findex)),
						errdetail("Rows outside its predicate would be counted as having no value."),
						errhint("Create the keyword index without a predicate and filter in the query.")));
	if (pg_class_aclcheck(RelationGetRelid(f->heap), GetUserId(), ACL_SELECT) != ACLCHECK_OK)
		aclcheck_error(ACLCHECK_NO_PRIV, get_relkind_objtype(f->heap->rd_rel->relkind), RelationGetRelationName(f->heap));
}

static void
finish_agg_sort(Tuplesortstate *agg, Tuplesortstate *out, TupleDesc desc, TupleTableSlot *in, bool nulls, int64 grand_total)
{
	TupleTableSlot *aslot = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
	char		cur_term[SIFT_MAX_TERM_BYTES];
	int			cur_len = 0;
	int64		cur_sum = 0,
				grand_counted = 0;
	bool		has_cur = false;

	tuplesort_performsort(agg);
	while (tuplesort_gettupleslot(agg, true, false, aslot, NULL))
	{
		bool		isnull;
		Datum		d0 = slot_getattr(aslot, 1, &isnull);
		text	   *t = DatumGetTextPP(d0);
		int			len = VARSIZE_ANY_EXHDR(t);
		int64		c = DatumGetInt64(slot_getattr(aslot, 2, &isnull));

		CHECK_FOR_INTERRUPTS();
		if (has_cur && sift_term_cmp(cur_term, cur_len, VARDATA_ANY(t), len) == 0)
			cur_sum += c;
		else
		{
			if (has_cur)
			{
				put_result(out, in, cur_term, cur_len, cur_sum);
				grand_counted += cur_sum;
			}
			Assert(len <= SIFT_MAX_TERM_BYTES);
			memcpy(cur_term, VARDATA_ANY(t), len);
			cur_len = len;
			cur_sum = c;
			has_cur = true;
		}
		if ((Pointer) t != DatumGetPointer(d0))
			pfree(t);
	}
	if (has_cur)
	{
		put_result(out, in, cur_term, cur_len, cur_sum);
		grand_counted += cur_sum;
	}
	if (nulls && grand_total > grand_counted)
		put_result(out, in, NULL, 0, grand_total - grand_counted);
	ExecDropSingleTupleTableSlot(aslot);
}

/* Forward heap fetch is linear in matches and beats O(chunks * |dict|) when dictionary work exceeds heap fetch cost. */
static bool
want_forward(const Facets *f, const SiftIndexState *fst, uint32 lo_sb)
{
	uint64		span = f->chunk_cut && f->nqsb > 0 && f->cutoff_sb > f->qsb[0].sb ? f->cutoff_sb - f->qsb[0].sb : 1;
	uint64		first_sb = f->nqsb > 0 ? f->qsb[0].sb : lo_sb;
	uint64		heap_sbs = f->chunk_cut ? Max((uint64) (RelationGetNumberOfBlocks(f->heap) + SIFT_SB_PAGES - 1) / SIFT_SB_PAGES, (uint64) f->cutoff_sb) : 0;
	uint64		est_chunks = (f->chunk_cut || lo_sb > 0) ? Min(Max(1ULL, (heap_sbs > first_sb ? heap_sbs - first_sb : 1ULL) / span), 256ULL) : 1ULL;
	uint64		thresh = Max(1ULL, ((uint64) f->total * 32) / est_chunks);

	return thresh < findex_dict_terms(f, fst, thresh);
}

static void
facet_results(ReturnSetInfo *rsinfo, Facets *f, const char *query, int len, bool nulls)
{
	AttrNumber	cols[] = {2, 1};
	Oid			ops[] = {InvalidOid, TextLessOperator},
				colls[] = {InvalidOid, C_COLLATION_OID},
				acols_op = TextLessOperator,
				acoll = C_COLLATION_OID;
	AttrNumber	acol = 1;
	bool		nulls_first[] = {false, false},
				anull = false;
	TupleTableSlot *in = MakeSingleTupleTableSlot(rsinfo->setDesc, &TTSOpsVirtual);
	TupleTableSlot *out = MakeSingleTupleTableSlot(rsinfo->setDesc, &TTSOpsMinimalTuple);
	Tuplesortstate *sort, *agg = NULL;
	int64		grand_total = 0;
	uint32		lo_sb = 0;

	get_sort_group_operators(INT8OID, false, false, true, NULL, NULL, &ops[0], NULL);
	sort = tuplesort_begin_heap(rsinfo->setDesc, 2, cols, ops, colls, nulls_first,
								work_mem, NULL, f->lim > 0 ? TUPLESORT_ALLOWBOUNDED : TUPLESORT_NONE);
	if (f->lim > 0)
		tuplesort_set_bound(sort, f->lim);
	for (;;)
	{
		SiftIndexState *fst;
		bool		use_forward,
					chunked;

		collect_matches(f, query, len, lo_sb, UINT32_MAX);
		if (f->total == 0)
			break;
		fst = sift_state_open(f->findex, f->chunkcx);
		use_forward = want_forward(f, fst, lo_sb);
		if (!use_forward)
		{
			prepare_fsegs(f, fst);
			if (f->chunk_cut && f->nqsb > 0)
				use_forward = want_forward(f, fst, lo_sb);
		}
		chunked = (lo_sb > 0 || f->chunk_cut);
		if (chunked && agg == NULL)
			agg = tuplesort_begin_heap(rsinfo->setDesc, 1, &acol, &acols_op, &acoll, &anull, work_mem, NULL, TUPLESORT_NONE);
		grand_total += f->total;
		if (use_forward)
			count_forward(f, fst, chunked ? agg : sort, in, chunked ? false : nulls);
		else
			count_dict(f, fst, chunked ? agg : sort, in, chunked ? false : nulls);
		sift_state_close(fst);
		for (int i = 0; i < f->nseg; i++)
			sift_seg_close(f->fseg[i].seg);
		if (!f->chunk_cut)
			break;
		SIFT_INVARIANT(f->cutoff_sb > lo_sb, "sift.facets chunk made no progress at sb %u", lo_sb);
		lo_sb = f->cutoff_sb;
		MemoryContextReset(f->chunkcx);
		f->qsb = NULL;
		f->nqsb = f->qsbcap = 0;
		f->rows = NULL;
		f->nrows = f->rowcap = 0;
		f->grp = NULL;
		f->fseg = NULL;
		f->nseg = 0;
		f->viewbytes = f->total = 0;
		f->chunk_cut = false;
	}
	if (agg != NULL)
	{
		finish_agg_sort(agg, sort, rsinfo->setDesc, in, nulls, grand_total);
		tuplesort_end(agg);
	}
	tuplesort_performsort(sort);
	for (int64 i = 0; (f->lim < 0 || i < f->lim) && tuplesort_gettupleslot(sort, true, false, out, NULL); i++)
	{
		CHECK_FOR_INTERRUPTS();
		tuplestore_puttupleslot(rsinfo->setResult, out);
	}
	ExecDropSingleTupleTableSlot(in);
	ExecDropSingleTupleTableSlot(out);
	tuplesort_end(sort);
}

/*
 * sift.facets(index regclass, facet_index regclass, query text, lim int DEFAULT 10,
 *             nulls bool DEFAULT false): (value text, count bigint), count descending then value.
 */
Datum
sift_facet_counts(PG_FUNCTION_ARGS)
{
	ReturnSetInfo *rsinfo = (ReturnSetInfo *) fcinfo->resultinfo;
	Facets		f = {0};
	text	   *query;
	bool		nulls = !PG_ARGISNULL(4) && PG_GETARG_BOOL(4);
	Oid			heapoid;

	InitMaterializedSRF(fcinfo, 0);
	if (PG_ARGISNULL(0) || PG_ARGISNULL(1) || PG_ARGISNULL(2))
		return (Datum) 0;
	f.lim = PG_ARGISNULL(3) ? -1 : PG_GETARG_INT32(3);
	if (!PG_ARGISNULL(3) && f.lim < 0)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("the limit must not be negative")));
	query = PG_GETARG_TEXT_PP(2);
	f.mcxt = sift_mem_allocset_create(CurrentMemoryContext, "sift facets");
	f.chunkcx = sift_mem_allocset_create(f.mcxt, "sift facet chunk");
	f.tmpcx = sift_mem_allocset_create(f.mcxt, "sift facet value");
	f.index = open_index(PG_GETARG_OID(0));
	f.findex = open_index(PG_GETARG_OID(1));
	sift_quarantine_require(f.index, "sift.facets");
	sift_quarantine_require(f.findex, "sift.facets");
	heapoid = f.index->rd_index->indrelid;
	f.heap = table_open(heapoid, AccessShareLock);
	check_indexes(&f);
	if (f.lim != 0 && !sift_facets_try_f2(rsinfo, f.heap, f.index, f.findex, VARDATA_ANY(query), VARSIZE_ANY_EXHDR(query), f.lim, nulls, f.mcxt))
		facet_results(rsinfo, &f, VARDATA_ANY(query), VARSIZE_ANY_EXHDR(query), nulls);
	table_close(f.heap, NoLock);
	index_close(f.findex, NoLock);
	index_close(f.index, NoLock);
	MemoryContextDelete(f.mcxt);
	return (Datum) 0;
}
