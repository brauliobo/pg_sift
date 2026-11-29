/*
 * bm25/facet/facet.c - sift.facets(): the number of visible matches of a query per value of a keyword
 * index.
 *
 * The matches of the query on the search index are collected once, as count(*) sees them (visibility
 * map, heap checks of the other pages, phrase recheck), into superblock groups with a 64-byte offset
 * row per page. Every value of the keyword index is a term of its dictionary, so its count is the
 * popcount of the AND of its posting groups with those: the heap is not read for the values. Values
 * are tried in descending order of an upper bound of their count (their df plus the write buffer
 * matches), which ends a top-k early; the NULL row (matches without a value) is the matches minus
 * the counted ones, so asking for it counts every value.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/table.h"
#include "access/tableam.h"
#include "catalog/index.h"
#include "catalog/objectaddress.h"
#include "catalog/pg_class.h"
#include "catalog/pg_index.h"
#include "executor/executor.h"
#include "funcapi.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "storage/predicate.h"
#include "utils/acl.h"
#include "utils/builtins.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"

#include "bm25/eval/eval.h"
#include "bm25/doc.h"
#include "bm25/facet/rls.h"
#include "bm25/wbuf.h"
#include "bm25/segment/segment.h"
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

/* A value in one immutable segment, or (seg -1) in the write buffer with info.df = its matches there */
typedef struct Entry
{
	uint64		off;			/* term bytes in Facets.terms */
	uint32		len;
	int			seg;
	SiftTermInfo info;
} Entry;

typedef struct Value
{
	const Entry *e;
	int			n;
	uint64		bound;			/* at least its count */
} Value;

typedef struct Res
{
	const char *term;			/* NULL: the matches without a value */
	int			len;
	int64		n;
} Res;

typedef struct WbufCount
{
	char		term[SIFT_MAX_TERM_BYTES + 1];	/* zero padded */
	int64		n;
} WbufCount;

/* An immutable segment of the keyword index and the query's groups as it holds them */
typedef struct FacetSeg
{
	SiftSegment *seg;
	bool		dirty;			/* a doc was vacuumed: groups are filtered by liveness on demand */
	const sift_grp **view;		/* per QSb; NULL: no live doc there */
	bool	   *viewed;
} FacetSeg;

typedef struct Facets
{
	MemoryContext mcxt;
	MemoryContext tmpcx;		/* one value's cursor */
	Relation	heap;
	Relation	index;
	Relation	findex;
	QSb		   *qsb;
	int			nqsb;
	int			qsbcap;
	Row		   *rows;
	int64		nrows;
	int64		rowcap;
	int64		total;			/* visible matches */
	sift_grp   *grp;			/* per QSb */
	FacetSeg   *fseg;
	int			nseg;
	char	   *terms;
	size_t		nterms;
	size_t		termcap;
	Entry	   *ent;
	int64		nent;
	int64		entcap;
	Res		   *res;
	int64		nres;
	int64		rescap;
	Size		viewbytes;		/* the dirty-SB views of the segments (view and viewed arrays) */
	Size		wbufbytes;		/* the counts of the values of the write buffers, while they are collected */
	int64		lim;			/* results wanted, < 0 all */
	bool		bounded;		/* results beyond lim are dropped while collecting */
	/* phrase recheck */
	SiftVis		vis;
	IndexInfo  *iinfo;
	TupleTableSlot *slot;
	EState	   *estate;
	SiftFacetRls *rls;			/* the matches the caller's row-level security policies show; NULL: no policy */
} Facets;

/* What the matches, the values and the results hold must fit work_mem: nothing here spills, and the values follow the keyword index */
static void
facet_budget(const Facets *f, Size vals)
{
	sift_budget_check(f->qsbcap * sizeof(QSb) + f->nqsb * sizeof(sift_grp) + f->rowcap * ROW_BYTES + f->termcap +
					  f->entcap * sizeof(Entry) + f->rescap * sizeof(Res) + f->viewbytes + f->wbufbytes + vals,
					  work_mem, "sift.facets", "work_mem", "facet a keyword index with fewer distinct values, or narrow the query");
}

/* p grown to bytes (a new array zeroed), once the budget holds it and extra: a work_mem past 1 GB still allocates no array past MaxAllocSize */
static void *
facet_grow(const Facets *f, void *p, Size bytes, Size extra)
{
	facet_budget(f, extra);
	if (bytes > MaxAllocSize)
		ereport(ERROR,
				(errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
				 errmsg("sift.facets needs %zu kB in one array, more than one allocation holds (%zu kB)", (size_t) (bytes / 1024), (size_t) (MaxAllocSize / 1024)),
				 errhint("Facet a keyword index with fewer distinct values, or narrow the query.")));
	return p ? repalloc(p, bytes) : MemoryContextAllocZero(f->mcxt, bytes);
}

static void
add_page(void *arg, BlockNumber blk, const uint64 *offmask)
{
	Facets	   *f = arg;
	uint32		sb = sift_block_sb(blk),
				page = blk & (SIFT_SB_PAGES - 1);
	QSb		   *q;

	if (f->nqsb == 0 || f->qsb[f->nqsb - 1].sb != sb)
	{
		if (f->nqsb == f->qsbcap)
		{
			f->qsbcap = Max(64, 2 * f->qsbcap);
			f->qsb = facet_grow(f, f->qsb, f->qsbcap * sizeof(QSb), 0);
		}
		f->qsb[f->nqsb++] = (QSb) {.sb = sb,.row = f->nrows};
	}
	q = &f->qsb[f->nqsb - 1];
	q->pages[page / 64] |= UINT64CONST(1) << (page % 64);
	if (f->nrows == f->rowcap)
	{
		f->rowcap = Max(256, 2 * f->rowcap);
		f->rows = facet_grow(f, f->rows, f->rowcap * ROW_BYTES, 0);
	}
	memcpy(f->rows[f->nrows++], offmask, ROW_BYTES);
}

/* The matches of a page that pass the policies, or all of them where there is none */
static void
queue_page(void *arg, BlockNumber blk, const uint64 *offmask)
{
	Facets	   *f = arg;

	sift_facet_rls_page(f->rls, blk, offmask);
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

static void
collect_matches(Facets *f, const char *query, int len)
{
	SiftIndexState *st = sift_state_open(f->index, f->mcxt);
	SiftQuery  *q = sift_state_query(st, query, len);
	SiftPlan   *plan = sift_plan_bind(st, &q, 1, 0);
	Snapshot	snapshot = GetActiveSnapshot();

	PredicateLockRelation(f->heap, snapshot);
	f->estate = CreateExecutorState();
	f->iinfo = BuildIndexInfo(f->index);
	f->slot = table_slot_create(f->heap, NULL);
	sift_vis_begin(&f->vis, f->heap, snapshot, f->index, sift_plan_dir_version(plan));
	f->rls = sift_facet_rls_begin(f->heap, snapshot, f->mcxt, add_page, f);
	f->total = sift_eval_pages(plan, &f->vis, facet_verify, f, f->rls ? queue_page : add_page, f);
	if (f->rls)
		f->total = sift_facet_rls_finish(f->rls);
	sift_vis_end(&f->vis);
	sift_state_close(st);
	ExecDropSingleTupleTableSlot(f->slot);
	FreeExecutorState(f->estate);

	f->grp = facet_grow(f, NULL, Max(f->nqsb, 1) * sizeof(sift_grp), 0);
	for (int i = 0; i < f->nqsb; i++)
	{
		f->grp[i] = (sift_grp) {.gid = f->qsb[i].sb,.w = ROW_BYTES,.off = (const uint8 *) f->rows[f->qsb[i].row]};
		memcpy(f->grp[i].pages, f->qsb[i].pages, sizeof(f->grp[i].pages));
	}
}

/* First QSb at or after lo whose superblock is at least sb */
static int
q_lower(const Facets *f, int lo, uint32 sb)
{
	int			hi = f->nqsb;

	SIFT_BISECT(int, mid, lo, hi, f->qsb[mid].sb < sb);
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

/* The query's group i restricted to the docs of seg that are live, its rows charged to the views; NULL when it has none there */
static const sift_grp *
live_group(Facets *f, SiftSegment *seg, int i)
{
	const QSb  *q = &f->qsb[i];
	SiftDocChunk dc;
	Row			kept[SIFT_SB_PAGES];
	sift_grp   *g;
	uint64		pages[SIFT_PAGEMASK_WORDS] = {0};
	int			n = 0,
				idx = 0;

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
	f->viewbytes += sizeof(sift_grp) + n * ROW_BYTES;
	facet_budget(f, 0);
	g = MemoryContextAlloc(f->mcxt, sizeof(sift_grp) + n * ROW_BYTES);
	*g = (sift_grp) {.gid = q->sb,.w = ROW_BYTES,.off = memcpy(g + 1, kept, n * ROW_BYTES)};
	memcpy(g->pages, pages, sizeof(pages));
	return g;
}

static const sift_grp *
seg_view(Facets *f, FacetSeg *fs, int i)
{
	if (!fs->dirty)
		return &f->grp[i];
	if (!fs->viewed[i])
	{
		fs->view[i] = live_group(f, fs->seg, i);
		fs->viewed[i] = true;
	}
	return fs->view[i];
}

static void
add_entry(Facets *f, const char *term, int len, int seg, const SiftTermInfo *info)
{
	if (f->nent == f->entcap)
	{
		f->entcap = Max(256, 2 * f->entcap);
		f->ent = facet_grow(f, f->ent, f->entcap * sizeof(Entry), 0);
	}
	if (f->nterms + len > f->termcap)
	{
		f->termcap = Max(4096, 2 * f->termcap + len);
		f->terms = facet_grow(f, f->terms, f->termcap, 0);
	}
	memcpy(f->terms + f->nterms, term, len);
	f->ent[f->nent++] = (Entry) {.off = f->nterms,.len = len,.seg = seg,.info = *info};
	f->nterms += len;
}

typedef struct DictVisit
{
	Facets	   *f;
	int			seg;
} DictVisit;

static bool
dict_visit(void *arg, const char *term, int len, const SiftTermInfo *info)
{
	DictVisit  *v = arg;

	add_entry(v->f, term, len, v->seg, info);
	CHECK_FOR_INTERRUPTS();
	return true;
}

/* Matches of the query by value among the docs of the write buffers (their records carry the value) */
static void
count_wbuf(Facets *f, const SiftSegEntry *entry, HTAB *tab)
{
	SiftWbufReader *r = sift_wbuf_open(f->findex, entry, f->mcxt, NULL, NULL);
	SiftWbufDoc	doc;

	while (sift_wbuf_next(r, &doc))
	{
		SiftKey		key = sift_key_from_tid(&doc.tid);
		int			i;
		WbufCount   *c;
		char		term[SIFT_MAX_TERM_BYTES + 1] = {0};
		bool		found;

		CHECK_FOR_INTERRUPTS();
		if (doc.deleted || doc.nterms == 0)
			continue;
		i = q_lower(f, 0, sift_block_sb(sift_key_block(key)));
		if (i == f->nqsb || f->qsb[i].sb != sift_block_sb(sift_key_block(key)) || !grp_has(&f->grp[i], key))
			continue;
		Assert(doc.nterms == 1);
		memcpy(term, doc.terms, doc.len[0]);
		c = hash_search(tab, term, HASH_ENTER, &found);
		c->n = found ? c->n + 1 : 1;
		if (!found)
		{
			f->wbufbytes += sizeof(WbufCount);
			facet_budget(f, 0);
		}
	}
	sift_wbuf_close(r);
}

static void
collect_entries(Facets *f, SiftIndexState *st)
{
	HTAB	   *wbuf = NULL;
	HASH_SEQ_STATUS seq;
	WbufCount   *c;

	f->fseg = MemoryContextAllocZero(f->mcxt, Max(st->dir->nsegs, 1) * sizeof(FacetSeg));
	for (int i = 0; i < st->dir->nsegs; i++)
	{
		const SiftSegEntry *entry = &st->dir->segs[i];

		if (entry->kind == SIFT_SEG_IMMUTABLE)
		{
			FacetSeg   *fs = &f->fseg[f->nseg];
			DictVisit	v = {f, f->nseg++};

			fs->seg = sift_seg_open(f->findex, entry, f->mcxt);
			fs->dirty = (entry->flags & SIFT_SEG_DIRTY) != 0;
			if (fs->dirty)
			{
				f->viewbytes += (Size) f->nqsb * (sizeof(sift_grp *) + 1);
				fs->view = facet_grow(f, NULL, f->nqsb * sizeof(sift_grp *), 0);
				fs->viewed = facet_grow(f, NULL, f->nqsb, 0);
			}
			sift_dict_scan(fs->seg->dict, NULL, 0, NULL, 0, dict_visit, &v);
			sift_sr_release(&fs->seg->sr);
			continue;
		}
		if (wbuf == NULL)
		{
			HASHCTL		ctl = {.keysize = SIFT_MAX_TERM_BYTES + 1,.entrysize = sizeof(WbufCount),.hcxt = f->mcxt};

			wbuf = hash_create("sift facet write buffer values", 64, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		}
		count_wbuf(f, entry, wbuf);
	}
	if (wbuf == NULL)
		return;
	hash_seq_init(&seq, wbuf);
	while ((c = hash_seq_search(&seq)) != NULL)
	{
		SiftTermInfo info = {.df = c->n};

		add_entry(f, c->term, strlen(c->term), -1, &info);
	}
	hash_destroy(wbuf);
	f->wbufbytes = 0;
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
		int			i = q_lower(f, 0, sb);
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
	int64		n = 0;
	int			i = 0;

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

static int64
count_value(Facets *f, const Value *v)
{
	int64		n = 0;

	for (int k = 0; k < v->n; k++)
	{
		const Entry *e = &v->e[k];

		if (e->seg < 0)
			n += e->info.df;
		else if (e->info.flags & SIFT_TERM_INLINE)
			n += count_inline(f, &f->fseg[e->seg], &e->info);
		else
			n += count_postings(f, &f->fseg[e->seg], &e->info);
	}
	return n;
}

static int
res_cmp(const Res *a, const Res *b)
{
	if (a->n != b->n)
		return a->n > b->n ? -1 : 1;
	if (a->term == NULL || b->term == NULL)
		return (a->term == NULL) - (b->term == NULL);
	return sift_term_cmp(a->term, a->len, b->term, b->len);
}

static int
res_qsort_cmp(const void *a, const void *b)
{
	return res_cmp(a, b);
}

/* The kept results of a bounded collection are a binary heap with the worst at the root (the last of the order of res_cmp), emit_results sorts them */
static void
res_up(Res *res, int64 i)
{
	Res			x = res[i];

	for (; i > 0 && res_cmp(&res[(i - 1) / 2], &x) < 0; i = (i - 1) / 2)
		res[i] = res[(i - 1) / 2];
	res[i] = x;
}

static void
res_down(Res *res, int64 n, int64 i)
{
	Res			x = res[i];

	for (int64 c; (c = 2 * i + 1) < n; i = c)
	{
		if (c + 1 < n && res_cmp(&res[c + 1], &res[c]) > 0)
			c++;
		if (res_cmp(&res[c], &x) <= 0)
			break;
		res[i] = res[c];
	}
	res[i] = x;
}

static void
res_add(Facets *f, Res r)
{
	if (f->nres == f->rescap && (!f->bounded || f->nres < f->lim))
	{
		f->rescap = Max(16, Min(2 * f->rescap, f->bounded ? f->lim : PG_INT64_MAX));
		f->res = facet_grow(f, f->res, f->rescap * sizeof(Res), 0);
	}
	if (!f->bounded)
		f->res[f->nres++] = r;
	else if (f->nres < f->lim)
	{
		f->res[f->nres] = r;
		res_up(f->res, f->nres++);
	}
	else if (res_cmp(&r, &f->res[0]) < 0)
	{
		f->res[0] = r;
		res_down(f->res, f->nres, 0);
	}
}

static int
ent_cmp(const void *a, const void *b, void *arg)
{
	const Facets *f = arg;
	const Entry *x = a,
			   *y = b;
	int			c = memcmp(f->terms + x->off, f->terms + y->off, Min(x->len, y->len));

	if (c)
		return c;
	return x->len != y->len ? (int) x->len - (int) y->len : x->seg - y->seg;
}

static bool
same_term(const Facets *f, const Entry *x, const Entry *y)
{
	return x->len == y->len && memcmp(f->terms + x->off, f->terms + y->off, x->len) == 0;
}

static int
val_cmp(const void *a, const void *b, void *arg)
{
	const Facets *f = arg;
	const Value *x = a,
			   *y = b;
	Res			rx = {f->terms + x->e->off, x->e->len, 0},
				ry = {f->terms + y->e->off, y->e->len, 0};

	if (x->bound != y->bound)
		return x->bound > y->bound ? -1 : 1;
	return res_cmp(&rx, &ry);
}

/* Run r of the entries, which the segments add each in term order: where it is and where it ends */
typedef struct EntRun
{
	int64		at;
	int64		end;
} EntRun;

static bool
run_before(const Facets *f, const EntRun *runs, int a, int b)
{
	return ent_cmp(&f->ent[runs[a].at], &f->ent[runs[b].at], (void *) f) < 0;
}

static void
run_down(const Facets *f, const EntRun *runs, int *heap, int n, int i)
{
	int			x = heap[i];

	for (int c; (c = 2 * i + 1) < n; i = c)
	{
		if (c + 1 < n && run_before(f, runs, heap[c + 1], heap[c]))
			c++;
		if (!run_before(f, runs, heap[c], x))
			break;
		heap[i] = heap[c];
	}
	heap[i] = x;
}

/* The entries in term order: the runs that the segments made are merged, O(V log S), a single run is in order already */
static void
sort_entries(Facets *f)
{
	EntRun	   *runs = palloc(Max(f->nseg + 1, 1) * sizeof(EntRun));
	int		   *heap;
	int			nruns = 0,
				nheap;
	Entry	   *out;
	int64		n = 0;

	for (int64 i = 0; i < f->nent; i++)
	{
		CHECK_FOR_INTERRUPTS();
		if (i == 0 || ent_cmp(&f->ent[i - 1], &f->ent[i], f) > 0)
		{
			if (nruns == f->nseg + 1)
			{
				qsort_arg(f->ent, f->nent, sizeof(Entry), ent_cmp, f);
				pfree(runs);
				return;
			}
			if (nruns > 0)
				runs[nruns - 1].end = i;
			runs[nruns++].at = i;
		}
	}
	if (nruns <= 1)
	{
		pfree(runs);
		return;
	}
	runs[nruns - 1].end = f->nent;
	heap = palloc(nruns * sizeof(int));
	out = facet_grow(f, NULL, f->entcap * sizeof(Entry), f->entcap * sizeof(Entry));
	for (int i = 0; i < nruns; i++)
		heap[i] = i;
	nheap = nruns;
	for (int i = nheap / 2 - 1; i >= 0; i--)
		run_down(f, runs, heap, nheap, i);
	while (nheap > 0)
	{
		EntRun	   *r = &runs[heap[0]];

		CHECK_FOR_INTERRUPTS();
		out[n++] = f->ent[r->at++];
		if (r->at == r->end)
			heap[0] = heap[--nheap];
		run_down(f, runs, heap, nheap, 0);
	}
	pfree(f->ent);
	f->ent = out;
	pfree(heap);
	pfree(runs);
}

/* The distinct values, most promising first */
static Value *
collect_values(Facets *f, int64 *nvals)
{
	Value	   *vals;
	int64		n = 0;

	sort_entries(f);
	vals = facet_grow(f, NULL, Max(f->nent, 1) * sizeof(Value), Max(f->nent, 1) * sizeof(Value));
	for (int64 i = 0, j; i < f->nent; i = j)
	{
		uint64		bound = 0;

		CHECK_FOR_INTERRUPTS();
		for (j = i; j < f->nent && same_term(f, &f->ent[i], &f->ent[j]); j++)
			bound += f->ent[j].info.df;
		vals[n++] = (Value) {.e = &f->ent[i],.n = j - i,.bound = Min(bound, f->total)};
	}
	qsort_arg(vals, n, sizeof(Value), val_cmp, f);
	*nvals = n;
	return vals;
}

/* No value that follows can beat the worst of a full top-k */
static bool
cannot_enter(const Facets *f, const Value *v)
{
	const Res  *worst;
	Res			r;

	if (!f->bounded || f->nres < f->lim)
		return false;
	worst = &f->res[0];
	r = (Res) {f->terms + v->e->off, v->e->len, v->bound};
	return res_cmp(&r, worst) > 0;
}

static void
count_values(Facets *f, bool nulls)
{
	int64		nvals,
				counted = 0;
	Value	   *vals = collect_values(f, &nvals);

	for (int64 i = 0; i < nvals; i++)
	{
		const Value *v = &vals[i];
		int64		n;

		if (f->bounded && f->nres == f->lim && v->bound < f->res[0].n)
			break;
		if (cannot_enter(f, v))
			continue;
		CHECK_FOR_INTERRUPTS();
		if ((n = count_value(f, v)) > 0)
		{
			counted += n;
			res_add(f, (Res) {f->terms + v->e->off, v->e->len, n});
		}
	}
	if (nulls && f->total > counted)
		res_add(f, (Res) {NULL, 0, f->total - counted});
}

static Relation
open_index(Oid oid)
{
	Relation	index = index_open(sift_rel_must_exist(oid), AccessShareLock);

	if (index->rd_rel->relam != sift_catalog()->am || index->rd_rel->relkind != RELKIND_INDEX)
		ereport(ERROR,
				(errcode(ERRCODE_WRONG_OBJECT_TYPE),
				 errmsg("\"%s\" is not a sift index", RelationGetRelationName(index))));
	if (!index->rd_index->indisvalid)
		ereport(ERROR,
				(errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
				 errmsg("index \"%s\" is not valid", RelationGetRelationName(index)),
				 errhint("Wait for its CREATE INDEX CONCURRENTLY to finish, or REINDEX it.")));
	return index;
}

static void
check_indexes(Facets *f)
{
	if (f->findex->rd_index->indrelid != f->index->rd_index->indrelid)
		ereport(ERROR,
				(errcode(ERRCODE_INVALID_PARAMETER_VALUE),
				 errmsg("indexes \"%s\" and \"%s\" are on different tables",
						RelationGetRelationName(f->index), RelationGetRelationName(f->findex)),
				 errhint("Create the keyword index on the table of the main index.")));
	if (sift_index_options(f->findex)->analyzer != SIFT_ANALYZER_KEYWORD)
		ereport(ERROR,
				(errcode(ERRCODE_INVALID_PARAMETER_VALUE),
				 errmsg("index \"%s\" is not a keyword index", RelationGetRelationName(f->findex)),
				 errhint("Create it with WITH (analyzer = keyword).")));
	if (!heap_attisnull(f->findex->rd_indextuple, Anum_pg_index_indpred, NULL))
		ereport(ERROR,
				(errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
				 errmsg("index \"%s\" is a partial index", RelationGetRelationName(f->findex)),
				 errdetail("Rows outside its predicate would be counted as having no value."),
				 errhint("Create the keyword index without a predicate and filter in the query.")));
	if (pg_class_aclcheck(RelationGetRelid(f->heap), GetUserId(), ACL_SELECT) != ACLCHECK_OK)
		aclcheck_error(ACLCHECK_NO_PRIV, get_relkind_objtype(f->heap->rd_rel->relkind),
					   RelationGetRelationName(f->heap));
}

static void
emit_results(ReturnSetInfo *rsinfo, Facets *f)
{
	qsort(f->res, f->nres, sizeof(Res), res_qsort_cmp);
	for (int64 i = 0; i < f->nres && (f->lim < 0 || i < f->lim); i++)
	{
		Datum		values[2];
		bool		nulls[2] = {f->res[i].term == NULL, false};

		CHECK_FOR_INTERRUPTS();
		values[0] = nulls[0] ? (Datum) 0 : PointerGetDatum(cstring_to_text_with_len(f->res[i].term, f->res[i].len));
		values[1] = Int64GetDatum(f->res[i].n);
		tuplestore_putvalues(rsinfo->setResult, rsinfo->setDesc, values, nulls);
	}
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
	SiftIndexState *fst;
	bool		nulls = !PG_ARGISNULL(4) && PG_GETARG_BOOL(4);
	Oid			heapoid;

	InitMaterializedSRF(fcinfo, 0);
	if (PG_ARGISNULL(0) || PG_ARGISNULL(1) || PG_ARGISNULL(2))
		return (Datum) 0;
	f.lim = PG_ARGISNULL(3) ? -1 : PG_GETARG_INT32(3);
	if (!PG_ARGISNULL(3) && f.lim < 0)
		ereport(ERROR,
				(errcode(ERRCODE_INVALID_PARAMETER_VALUE),
				 errmsg("the limit must not be negative")));
	f.bounded = f.lim >= 0 && !nulls;
	query = PG_GETARG_TEXT_PP(2);
	f.mcxt = sift_mem_allocset_create(CurrentMemoryContext, "sift facets");
	f.tmpcx = sift_mem_allocset_create(f.mcxt, "sift facet value");
	f.index = open_index(PG_GETARG_OID(0));
	f.findex = open_index(PG_GETARG_OID(1));
	sift_quarantine_require(f.index, "sift.facets");
	sift_quarantine_require(f.findex, "sift.facets");
	heapoid = f.index->rd_index->indrelid;
	f.heap = table_open(heapoid, AccessShareLock);
	check_indexes(&f);
	if (f.lim != 0)
	{
		collect_matches(&f, VARDATA_ANY(query), VARSIZE_ANY_EXHDR(query));
		if (f.total > 0)
		{
			fst = sift_state_open(f.findex, f.mcxt);
			collect_entries(&f, fst);
			count_values(&f, nulls);
			sift_state_close(fst);
			for (int i = 0; i < f.nseg; i++)
				sift_seg_close(f.fseg[i].seg);
			emit_results(rsinfo, &f);
		}
	}
	table_close(f.heap, NoLock);
	index_close(f.findex, NoLock);
	index_close(f.index, NoLock);
	MemoryContextDelete(f.mcxt);
	return (Datum) 0;
}
