/*
 * auxfn.c - what FTS5 calls auxiliary functions: highlight, snippet and bm25 on a row or on any text; registers them
 * and the facets of auxfn_facets.c. The highlight and snippet engine is rust/crates/sift-sqlite/src/highlight.rs.
 */
#include "vtab.h"

SQLITE_EXTENSION_INIT3

static SqCursor *
cursor_arg(sqlite3_context *ctx, sqlite3_value *v, const char *fn)
{
	SqCursor   *c = sqlite3_value_pointer(v, "sift_cursor");

	if (c == NULL || c->mode == SC_EOF || c->nqs == 0)
	{
		char	   *msg = sqlite3_mprintf("%s: the first argument is the table, in a query with MATCH", fn);

		sqlite3_result_error(ctx, msg, -1);
		sqlite3_free(msg);
		return NULL;
	}
	return c;
}

static SqQuery
query_arg(sqlite3_value *v)
{
	const char *s = (const char *) sqlite3_value_text(v);

	return (SqQuery) {s, s ? sqlite3_value_bytes(v) : 0};
}

static void
init_highlighter(SqVtab *vt, const SqQuery *queries, size_t nqueries, SqMatchIndex **slot)
{
	SqHighlightInit init = {.queries = queries, .nqueries = nqueries, .opts = &vt->opts};
	SqFailure	failure = {0};

	sq_highlight(slot, &init, NULL, &failure);
	sq_failure_check(&failure);
}

static void
render_highlighter(SqMatchIndex **slot, sqlite3_context *ctx, SqVtab *vt, SqQuery text, int col,
				   sqlite3_value *vopen, sqlite3_value *vclose, sqlite3_value *vellipsis, int ntokens, bool snip)
{
	SqHighlightRender r = {.routines = sqlite3_api, .db = vt->db, .context = ctx,
		.parts = {text, query_arg(vopen), query_arg(vclose), snip ? query_arg(vellipsis) : (SqQuery) {NULL, 0}},
		.col = col, .ntokens = ntokens, .snippet = snip};
	SqFailure	failure = {0};

	sq_highlight(slot, NULL, &r, &failure);
	sq_failure_check(&failure);
}

/* ---------- the overloads, on the cursor of the row being read ---------- */

static void
on_row_text(sqlite3_context *ctx, sqlite3_value **argv, const char *fn, bool snip)
{
	SqCursor   *c = cursor_arg(ctx, argv[0], fn);
	SqVtab	   *vt;
	int			col = sqlite3_value_int(argv[1]);
	MemoryContext old;
	SqStore    *prev;
	bool		failed = false;

	if (c == NULL)
		return;
	vt = c->vt;
	old = sq_enter();
	prev = sq_store_enter(vt->st);
	SQ_TRY();
	{
		SqQuery row = sq_vt_doc_text(vt, c->rowid, col, false);

		if (row.text)
		{
			if (c->mi == NULL)
				init_highlighter(vt, c->texts, c->nqs, &c->mi);
			render_highlighter(&c->mi, ctx, vt, row, col, argv[2], argv[3],
							   snip ? argv[4] : NULL, snip ? sqlite3_value_int(argv[5]) : 0, snip);
		}
	}
	SQ_CATCH();
	failed = true;
	sq_store_recover(vt->st);
	SQ_END();
	if (failed)
		sqlite3_result_error(ctx, sq_errmsg(), -1);
	sq_store_leave(prev);
	sq_leave(old);
}

static void
fn_highlight(sqlite3_context *ctx, int argc, sqlite3_value **argv)
{
	on_row_text(ctx, argv, "sift_highlight", false);
}

static void
fn_snippet(sqlite3_context *ctx, int argc, sqlite3_value **argv)
{
	on_row_text(ctx, argv, "sift_snippet", true);
}

static void
fn_bm25(sqlite3_context *ctx, int argc, sqlite3_value **argv)
{
	SqCursor   *c = cursor_arg(ctx, argv[0], "sift_bm25");

	if (c == NULL)
		return;
	if (c->mode != SC_RANK)
		sqlite3_result_error(ctx, "sift_bm25: the scan is not ranked; select rank or ORDER BY rank", -1);
	else
		sqlite3_result_double(ctx, -c->score);
}

int
sq_aux_find_function(sqlite3_vtab *pVtab, int nArg, const char *zName,
					 void (**pxFunc) (sqlite3_context *, int, sqlite3_value **), void **ppArg)
{
	if (nArg == 4 && strcmp(zName, "sift_highlight") == 0)
		*pxFunc = fn_highlight;
	else if (nArg == 6 && strcmp(zName, "sift_snippet") == 0)
		*pxFunc = fn_snippet;
	else if (nArg == 1 && strcmp(zName, "sift_bm25") == 0)
		*pxFunc = fn_bm25;
	else
		return 0;
	return 1;
}

/* ---------- the same on any text ---------- */

typedef struct TextAux
{
	SqVtab	   *vt;
	char	   *qstr;
	size_t		qlen;
	SqMatchIndex *mi;
} TextAux;

static void
text_aux_free(void *p)
{
	TextAux    *aux = p;

	sq_highlight(&aux->mi, NULL, NULL, NULL);
	free(aux->qstr);
	free(aux);
}

static TextAux *
text_index(sqlite3_context *ctx, SqVtab *vt, sqlite3_value *qarg)
{
	SqQuery		query = query_arg(qarg);
	TextAux    *aux = sqlite3_get_auxdata(ctx, 2);
	SqMatchIndex *mi = NULL;

	if (aux && aux->vt == vt && aux->qlen == (size_t) query.len && (query.len == 0 || memcmp(aux->qstr, query.text, query.len) == 0))
		return aux;
	init_highlighter(vt, &query, 1, &mi);
	aux = calloc(1, sizeof(TextAux));
	aux->vt = vt;
	aux->qstr = malloc(query.len + 1);
	if (query.len)
		memcpy(aux->qstr, query.text, query.len);
	aux->qstr[query.len] = '\0';
	aux->qlen = query.len;
	aux->mi = mi;
	sqlite3_set_auxdata(ctx, 2, aux, text_aux_free);
	return aux;
}

static void
text_function(sqlite3_context *ctx, sqlite3_value **argv, bool snip)
{
	SqVtab	   *vt = sq_find_table(sqlite3_user_data(ctx), (const char *) sqlite3_value_text(argv[0]));
	MemoryContext old;
	SqStore    *prev;
	bool		failed = false;

	if (vt == NULL)
	{
		sqlite3_result_error(ctx, "no such sift table", -1);
		return;
	}
	old = sq_enter();
	prev = sq_store_enter(vt->st);
	SQ_TRY();
	{
		TextAux    *aux = text_index(ctx, vt, argv[2]);

		render_highlighter(&aux->mi, ctx, vt, query_arg(argv[1]), -1, argv[3], argv[4],
						   snip ? argv[5] : NULL, snip ? sqlite3_value_int(argv[6]) : 0, snip);
	}
	SQ_CATCH();
	failed = true;
	sq_store_recover(vt->st);
	SQ_END();
	if (failed)
		sqlite3_result_error(ctx, sq_errmsg(), -1);
	sq_store_leave(prev);
	sq_leave(old);
}

static void
fn_highlight_text(sqlite3_context *ctx, int argc, sqlite3_value **argv)
{
	text_function(ctx, argv, false);
}

static void
fn_snippet_text(sqlite3_context *ctx, int argc, sqlite3_value **argv)
{
	text_function(ctx, argv, true);
}

/* ---------- registration ---------- */

int
sq_aux_init(sqlite3 *db, SqConn *conn)
{
	int			rc = SQLITE_OK;

	rc = sqlite3_overload_function(db, "sift_highlight", 4);
	if (rc == SQLITE_OK)
		rc = sqlite3_overload_function(db, "sift_snippet", 6);
	if (rc == SQLITE_OK)
		rc = sqlite3_overload_function(db, "sift_bm25", 1);
	if (rc == SQLITE_OK)
		rc = sqlite3_create_function(db, "sift_highlight_text", 5, SQLITE_UTF8, conn, fn_highlight_text, NULL, NULL);
	if (rc == SQLITE_OK)
		rc = sqlite3_create_function(db, "sift_snippet_text", 7, SQLITE_UTF8, conn, fn_snippet_text, NULL, NULL);
	if (rc == SQLITE_OK)
		rc = sq_facets_init(sqlite3_api, db, conn);
	return rc;
}
