/*
 * content.c - where the text of a document comes from: the table's own <t>_content, the user's table, or none.
 */
#include "vtab_int.h"

SQLITE_EXTENSION_INIT3

/* ---------- content: where the text of a document comes from ---------- */

char *
shadow(const SqVtab *vt, const char *suffix)
{
	return sqlite3_mprintf("\"%w\".\"%w_%s\"", vt->schema, vt->name, suffix);
}

char *
col_list(const SqVtab *vt, const char *prefix)
{
	char	   *s = sqlite3_mprintf("%s", "");

	for (int i = 0; i < vt->ncols; i++)
	{
		char	   *t = sqlite3_mprintf("%s%s%sc%d", s, i ? ", " : "", prefix, i);

		sqlite3_free(s);
		s = t;
	}
	return s;
}

/* The table that holds the text, its id column and its columns, as SQL */
static void
source(const SqVtab *vt, char **table, char **idcol, char **cols)
{
	if (vt->content == SQ_CONTENT_INTERNAL)
	{
		*table = shadow(vt, "content");
		*idcol = sqlite3_mprintf("id");
		*cols = col_list(vt, "");
		return;
	}
	*table = sqlite3_mprintf("\"%w\".\"%w\"", vt->schema, vt->ext_table);
	*idcol = sqlite3_mprintf("\"%w\"", vt->ext_rowid);
	*cols = sqlite3_mprintf("%s", "");
	for (int i = 0; i < vt->ncols; i++)
	{
		char	   *t = sqlite3_mprintf("%s%s\"%w\"", *cols, i ? ", " : "", vt->cols[i]);

		sqlite3_free(*cols);
		*cols = t;
	}
}

sqlite3_stmt *
source_stmt(SqVtab *vt, SourceQuery kind, int flags)
{
	sqlite3_stmt *q;
	char	   *t,
			   *id,
			   *cl;
	char	   *sql;
	int			rc;

	if (vt->content == SQ_CONTENT_NONE)
		sq_error_set(ERRCODE_FEATURE_NOT_SUPPORTED, "sift: table \"%s\" is contentless: it keeps no text to read", vt->name);
	source(vt, &t, &id, &cl);
	if (kind == SRC_ROW)
		sql = sqlite3_mprintf("SELECT %s FROM %s WHERE %s = ?1", cl, t, id);
	else if (kind == SRC_ID)
		sql = sqlite3_mprintf("SELECT %s FROM %s WHERE %s = ?1", id, t, id);
	else if (kind == SRC_IDS)
		sql = sqlite3_mprintf("SELECT %s FROM %s ORDER BY %s", id, t, id);
	else
		sql = sqlite3_mprintf("SELECT %s, %s FROM %s ORDER BY %s", id, cl, t, id);
	rc = sqlite3_prepare_v3(vt->db, sql, -1, flags, &q, NULL);
	sqlite3_free(sql);
	sqlite3_free(t);
	sqlite3_free(id);
	sqlite3_free(cl);
	if (rc != SQLITE_OK)
		elog(ERROR, "sift: %s", sqlite3_errmsg(vt->db));
	return q;
}

/* The text of a document for the searches of rust/crates/sift-sqlite/src/sys/search.rs: returns its length, and copies it when there is room */
size_t
sq_row_text(SqVtab *vt, SiftKey key, char *dst, size_t room, SqFailure *failure)
{
	MemoryContext old = sq_enter();
	size_t volatile len = 0;

	SQ_TRY();
	{
		SqQuery	row = sq_vt_doc_text(vt, sq_key_rowid(key), -1, true);

		len = row.len;
		if (len <= room)
			memcpy(dst, row.text, len);
	}
	SQ_CATCH();
	sq_failure_keep(failure);
	SQ_END();
	sq_leave(old);
	return len;
}

/* What a search of the segments the table has now needs. The caller has loaded the directory and written the buffer */
void
sq_search_call(SqVtab *vt, const SqQuery *queries, int n, SqSearchCall *call)
{
	const SqDirectory *dir = sq_store_dir(vt->st);
	SqInvOp		op = {.tag = SQ_INV_PREPARE, .prepare.bytes = (size_t) vt->cache_kib * 1024};

	sq_store_content(vt->st, op.prepare.content);
	sq_inv_op(&vt->pend, op);
	*call = (SqSearchCall) {.vt = vt, .st = vt->st, .segs = dir->segs, .nsegs = dir->nsegs, .queries = queries, .nqueries = n,
		.name = vt->name, .opts = &vt->opts, .budget = (size_t) work_mem * 1024, .blocks = sq_store_hw(vt->st), .parallel = vt->parallel,
		.state = vt->pend};
}

SqQuery
sq_vt_doc_text(SqVtab *vt, int64_t rowid, int col, bool indexed)
{
	sqlite3_stmt *q;
	StringInfoData buf;

	if (!indexed && vt->content == SQ_CONTENT_NONE)
		return (SqQuery) {0};
	q = row_stmt(vt);
	sqlite3_bind_int64(q, 1, rowid);
	if (sqlite3_step(q) != SQLITE_ROW)
	{
		row_stmt_give_back(vt, q);
		if (indexed)
			elog(ERROR, "sift: document %lld has no stored text", (long long) rowid);
		return (SqQuery) {0};
	}
	initStringInfo(&buf);
	for (int i = 0; i < vt->ncols; i++)
		if (col < 0 || col == i)
		{
			if (indexed ? i : buf.len)
				appendStringInfoChar(&buf, indexed ? SIFT_FIELD_SEP : ' ');
			appendBinaryStringInfo(&buf, sqlite3_column_text(q, i), sqlite3_column_bytes(q, i));
		}
	row_stmt_give_back(vt, q);
	return (SqQuery) {buf.data, buf.len};
}
