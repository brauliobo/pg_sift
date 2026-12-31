/*
 * auxfn_facets.c - what sift_facets(table, facet, query[, lim[, nulls]]) still needs from C: the matches of the query and the
 * segments of the facet table. The table itself is rust/crates/sift-sqlite (facet_table.rs).
 */
#include "vtab.h"
#include "core/cachebudget.h"

/* FacetInput of rust/crates/sift-sqlite/src/sys/engine.rs. Everything it points to goes with it */
typedef struct SqFacetInput
{
	MemoryContext cx;
	const char *schema;
	const char *table;
	const SiftSegEntry *segs;
	size_t		nsegs;
	const uint32 *pages;			/* the blocks with a match, ascending */
	const uint32 *rows;				/* offsets 1..32 of each (rowids map to those only) */
	size_t		npages;
	size_t		budget;
	uint64		content[2];			/* another value whenever the pages of the facet table may have changed */
	uint32		chunk_bytes;
	uint32		blocks;
	char		error[1024];
} SqFacetInput;

typedef struct Matches
{
	uint32	   *pages;
	uint32	   *rows;
	size_t		n,
				cap;
} Matches;

static uint32 *
grown(uint32 *a, size_t cap)
{
	return a ? repalloc_huge(a, cap * sizeof(uint32)) : palloc(cap * sizeof(uint32));
}

static void
add_page(void *arg, BlockNumber blk, const uint64 *offmask)
{
	Matches    *m = arg;

	if (m->n == m->cap)
	{
		m->cap = m->cap ? m->cap * 2 : 1024;
		sift_budget_check(2 * m->cap * sizeof(uint32), work_mem, "sift_facets", "sift_work_mem()", "a narrower query");
		m->pages = grown(m->pages, m->cap);
		m->rows = grown(m->rows, m->cap);
	}
	m->pages[m->n] = blk;
	m->rows[m->n++] = (uint32) offmask[0];
}

static void
query_matches(SqVtab *vt, const char *q, int qlen, SqFacetInput *in)
{
	Matches		m = {0};
	SiftIndexState *state;
	SiftQuery  *qs[1];
	SiftVis		vis = {.use_vm = true};

	sq_store_refresh(vt->st, true);
	sq_vt_flush(vt, false);
	state = sift_state_open(sq_store_rel(vt->st), CurrentMemoryContext);
	qs[0] = sift_state_query(state, q, qlen);
	sift_eval_pages(sift_plan_bind(state, qs, 1, 0), &vis, sq_vt_verify, vt, add_page, &m);
	in->pages = m.pages;
	in->rows = m.rows;
	in->npages = m.n;
}

static void
facet_segments(SqVtab *ft, SqFacetInput *in)
{
	const SiftDirSnapshot *dir;

	sq_store_refresh(ft->st, true);
	sq_vt_flush(ft, false);
	dir = sq_store_dir(ft->st);
	in->schema = ft->schema;
	in->table = ft->name;
	in->segs = dir->segs;
	in->nsegs = dir->nsegs;
	in->budget = (size_t) work_mem * 1024;
	sq_store_content(ft->st, in->content);
	in->chunk_bytes = sq_store_chunk_bytes(ft->st);
	in->blocks = sq_store_hw(ft->st);
}

/* False: in->error says why. The caller frees in either way */
bool
sq_facet_input(SqConn *conn, const char *table, const char *facet, const char *q, int qlen, SqFacetInput *in)
{
	SqVtab	   *vt = sq_find_table(conn, table),
			   *ft = sq_find_table(conn, facet);
	SqStore    *prev;
	MemoryContext old,
				call;

	if (vt == NULL || ft == NULL)
	{
		snprintf(in->error, sizeof(in->error), "sift_facets: no such sift table: %s", vt == NULL ? table : facet);
		return false;
	}
	old = sq_enter();
	call = CurrentMemoryContext;
	in->cx = AllocSetContextCreate(NULL, "sift facets", ALLOCSET_DEFAULT_SIZES);
	SQ_TRY();
	MemoryContextSwitchTo(in->cx);
	prev = sq_store_enter(vt->st);
	query_matches(vt, q, qlen, in);
	sq_store_leave(prev);
	prev = sq_store_enter(ft->st);
	facet_segments(ft, in);
	sq_store_leave(prev);
	SQ_CATCH();
	snprintf(in->error, sizeof(in->error), "%s", sq_errmsg());
	sq_store_recover(vt->st);
	sq_store_recover(ft->st);
	SQ_END();
	MemoryContextSwitchTo(call);
	sq_leave(old);
	return in->error[0] == '\0';
}

void
sq_facet_input_free(SqFacetInput *in)
{
	if (in->cx)
		MemoryContextDelete(in->cx);
}
