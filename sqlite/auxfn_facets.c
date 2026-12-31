/*
 * auxfn_facets.c - what sift_facets(table, facet, query[, lim[, nulls]]) still needs from C: the search of the query and the
 * segments of the facet table. The table itself is rust/crates/sift-sqlite (facet_table.rs).
 */
#include "vtab.h"

/* FacetInput of rust/crates/sift-sqlite/src/sys/engine.rs */
typedef struct SqFacetInput
{
	SqSearchCall search;
	SqQuery		query;
	const char *query_schema;
	const char *schema;
	const char *table;
	const SiftSegEntry *segs;
	size_t		nsegs;
	uint64		content[2];			/* another value whenever the pages of the facet table may have changed */
	uint32		query_chunk_bytes;
	uint32		chunk_bytes;
	uint32		blocks;
} SqFacetInput;

static void
load(SqVtab *vt)
{
	SqStore    *prev = sq_store_enter(vt->st);

	sq_store_refresh(vt->st, true);
	sq_vt_flush(vt, false);
	sq_store_leave(prev);
}

void
sq_facet_input(SqConn *conn, const char *table, const char *facet, const char *q, int qlen, SqFacetInput *in, SqFailure *failure)
{
	SqVtab	   *vt = sq_find_table(conn, table),
			   *ft = sq_find_table(conn, facet);
	MemoryContext old = sq_enter();

	SQ_TRY();
	{
		if (vt == NULL || ft == NULL)
			elog(ERROR, "sift_facets: no such sift table: %s", vt == NULL ? table : facet);
		load(vt);
		load(ft);
		*in = (SqFacetInput) {.query = {q ? q : "", qlen}, .query_schema = vt->schema, .schema = ft->schema, .table = ft->name,
			.segs = sq_store_dir(ft->st)->segs, .nsegs = sq_store_dir(ft->st)->nsegs, .query_chunk_bytes = sq_store_chunk_bytes(vt->st),
			.chunk_bytes = sq_store_chunk_bytes(ft->st), .blocks = sq_store_hw(ft->st)};
		sq_store_content(ft->st, in->content);
		sq_search_call(vt, &in->query, 1, &in->search);
	}
	SQ_CATCH();
	sq_failure_keep(failure);
	if (vt && ft)
	{
		sq_store_recover(vt->st);
		sq_store_recover(ft->st);
	}
	SQ_END();
	sq_leave(old);
}
