/*
 * write.c - the write path and the upkeep of the SQLite table: the analyzer and the in-memory buffer, flush and merge of segments,
 * xUpdate, the commands (INSERT INTO t(t, rank) VALUES('merge', 4)), rebuild and the integrity check.
 */
#include "vtab_int.h"
#include "store_int.h"

SQLITE_EXTENSION_INIT3

/* ---------- indexing ---------- */

#define SQ_PENDING_BYTE_LIMIT ((uint64) 128 << 20)

static void
check_rowid(sqlite3_int64 rowid)
{
	if (rowid < 0 || rowid >= SQ_ROWID_MAX)
		elog(ERROR, "sift: rowid %lld is out of range (0 to %lld)", (long long) rowid, (long long) SQ_ROWID_MAX - 1);
}

static void
index_doc(SqVtab *vt, sqlite3_int64 rowid, sqlite3_value **cols)
{
	StringInfoData buf;
	SqFailure	failure = {0};
	SqAddCall	call;

	initStringInfo(&buf);
	for (int i = 0; i < vt->ncols; i++)
	{
		if (i)
			appendStringInfoChar(&buf, SIFT_FIELD_SEP);
		appendBinaryStringInfo(&buf, sqlite3_value_text(cols[i]), sqlite3_value_bytes(cols[i]));
	}
	call = (SqAddCall) {.text = (const uint8 *) buf.data, .len = buf.len, .opts = &vt->opts};
	sq_inv_op(&vt->pend, (SqInvOp) {SQ_INV_ADD, .add = {sq_key(rowid), &call, &failure}});
	pfree(buf.data);
	sq_failure_check(&failure);
	if ((int64_t) sq_inv_postings(&vt->pend) > vt->pending_postings || sq_inv_bytes(&vt->pend) > SQ_PENDING_BYTE_LIMIT)
		sq_vt_flush(vt, false);
}

/* ---------- segments: flush, merge ---------- */

static int
fanin(const SqVtab *vt)
{
	return vt->automerge >= 2 ? vt->automerge : SIFT_MERGE_FANIN;
}

/* Merge steps by the tier policy, at most max of them; each is a bounded rewrite of a few segments */
static int
merge_steps(SqVtab *vt, int64_t max)
{
	uint64		sel[SIFT_DIR_POLICY_MAX];
	int64_t		steps = 0;

	while (steps < max)
	{
		int			n = sq_merge_pick(vt->st, false, fanin(vt), sel);

		if (n == 0)
			break;
		sq_merge(vt->st, sel, n);
		steps++;
	}
	return steps;
}

/* Everything into one segment, a few of the smallest at a time */
static void
optimize(SqVtab *vt)
{
	uint64		sel[SIFT_DIR_POLICY_MAX];
	int			at_once = 2 * fanin(vt);

	for (;;)
	{
		int			n = sq_merge_pick(vt->st, true, 2, sel);

		if (n == 0)
			break;
		sq_merge(vt->st, sel, Min(n, at_once));
		if (n <= at_once)
			break;
	}
}

void
sq_vt_flush(SqVtab *vt, bool automerge)
{
	if (!sq_inv_empty(&vt->pend))
	{
		if (sq_store_dir(vt->st)->nsegs >= SIFT_DIR_POLICY_MAX - 1 && merge_steps(vt, 1) == 0)
			optimize(vt);
		sq_inv_write(&vt->pend, vt->st);
	}
	else
		sq_inv_clear(&vt->pend);
	sq_store_flush_pages(vt->st);
	if (automerge && vt->automerge >= 2)
		merge_steps(vt, INT64_MAX);
}

static bool
any_dirty(const SqVtab *vt)
{
	const SqDirectory *dir = sq_store_dir(vt->st);

	for (int i = 0; i < dir->nsegs; i++)
		if (dir->segs[i].flags & SIFT_SEG_DIRTY)
			return true;
	return false;
}

/* ---------- writes ---------- */

/* The statement of one row of the content table, prepared once for as long as the table keeps its name (sq_vtab_reset_stmts) */
static sqlite3_stmt *
content_stmt(SqVtab *vt, sqlite3_stmt **slot, char *(*sql_of) (SqVtab *))
{
	if (*slot == NULL)
	{
		char	   *sql = sql_of(vt);
		int			rc = sqlite3_prepare_v3(vt->db, sql, -1, SQLITE_PREPARE_PERSISTENT, slot, NULL);

		sqlite3_free(sql);
		if (rc != SQLITE_OK)
			elog(ERROR, "sift: %s", sqlite3_errmsg(vt->db));
	}
	return *slot;
}

static char *
insert_sql(SqVtab *vt)
{
	sqlite3_str *s = sqlite3_str_new(vt->db);
	char	   *t = shadow(vt, "content");

	sqlite3_str_appendf(s, "INSERT INTO %s(id", t);
	for (int i = 0; i < vt->ncols; i++)
		sqlite3_str_appendf(s, ", c%d", i);
	sqlite3_str_appendf(s, ") VALUES(?1");
	for (int i = 0; i < vt->ncols; i++)
		sqlite3_str_appendf(s, ", ?%d", i + 3);
	sqlite3_str_appendf(s, ")");
	sqlite3_free(t);
	return sqlite3_str_finish(s);
}

static char *
update_sql(SqVtab *vt)
{
	sqlite3_str *s = sqlite3_str_new(vt->db);
	char	   *t = shadow(vt, "content");

	sqlite3_str_appendf(s, "UPDATE %s SET id = ?1", t);
	for (int i = 0; i < vt->ncols; i++)
		sqlite3_str_appendf(s, ", c%d = ?%d", i, i + 3);
	sqlite3_str_appendf(s, " WHERE id = ?2");
	sqlite3_free(t);
	return sqlite3_str_finish(s);
}

static char *
delete_sql(SqVtab *vt)
{
	char	   *t = shadow(vt, "content"),
			   *sql = sqlite3_mprintf("DELETE FROM %s WHERE id = ?1", t);

	sqlite3_free(t);
	return sql;
}

/* Runs a statement of the content table to its end, whatever its result, and leaves it ready for the next row */
static void
content_run(SqVtab *vt, sqlite3_stmt *q)
{
	int			rc = sqlite3_step(q);
	char	   *msg = rc == SQLITE_DONE ? NULL : sqlite3_mprintf("%s", sqlite3_errmsg(vt->db));

	sqlite3_reset(q);
	sqlite3_clear_bindings(q);
	if (msg)
		sq_error_set(ERRCODE_INTERNAL_ERROR, "%s", msg);
}

/* The internal content table: INSERT or UPDATE of one row, whose rowid is returned */
static void
content_write(SqVtab *vt, sqlite3_int64 oldid, sqlite3_value *newid, sqlite3_value **cols, sqlite3_int64 *rowid)
{
	sqlite3_stmt *q = oldid >= 0 ? content_stmt(vt, &vt->upd_stmt, update_sql) : content_stmt(vt, &vt->ins_stmt, insert_sql);

	if (sqlite3_value_type(newid) == SQLITE_NULL)
		sqlite3_bind_null(q, 1);
	else
		sqlite3_bind_value(q, 1, newid);
	if (oldid >= 0)
		sqlite3_bind_int64(q, 2, oldid);
	for (int i = 0; i < vt->ncols; i++)
		sqlite3_bind_value(q, i + 3, cols[i]);
	content_run(vt, q);
	*rowid = oldid >= 0 && sqlite3_value_type(newid) == SQLITE_NULL ? oldid : sqlite3_last_insert_rowid(vt->db);
	if (oldid >= 0 && sqlite3_value_type(newid) != SQLITE_NULL)
		*rowid = sqlite3_value_int64(newid);
}

static void
index_remove(SqVtab *vt, sqlite3_int64 rowid)
{
	SiftKey		key = sq_key(rowid);

	if (!sq_inv_remove(&vt->pend, key))
		sq_delete_key(vt->st, key);
}

static void
content_delete(SqVtab *vt, sqlite3_int64 rowid)
{
	sqlite3_stmt *q = content_stmt(vt, &vt->del_stmt, delete_sql);

	sqlite3_bind_int64(q, 1, rowid);
	content_run(vt, q);
}

static void
clear_index(SqVtab *vt)
{
	const SqDirectory *dir = sq_store_dir(vt->st);

	sq_inv_clear(&vt->pend);
	sq_store_flush_pages(vt->st);
	while (dir->nsegs)
		sq_store_retire(vt->st, dir->segs[0].gen);
}

/* Reads every document of the content source again: the index is rebuilt from the text */
static void
rebuild(SqVtab *vt)
{
	sqlite3_stmt *q;

	clear_index(vt);
	q = source_stmt(vt, SRC_ALL, 0);
	while (sqlite3_step(q) == SQLITE_ROW)
	{
		sqlite3_value *cols[SIFT_MAX_FIELDS];

		for (int i = 0; i < vt->ncols; i++)
			cols[i] = sqlite3_column_value(q, i + 1);
		check_rowid(sqlite3_column_int64(q, 0));
		index_doc(vt, sqlite3_column_int64(q, 0), cols);
	}
	sqlite3_finalize(q);
	sq_vt_flush(vt, true);
}

/* ---------- integrity check ---------- */

#define BAD(...) sq_error_set(ERRCODE_INDEX_CORRUPTED, "sift: integrity-check: " __VA_ARGS__)

static int64_t
check_rows(SqVtab *vt, const SiftSegEntry *e)
{
	int64_t		lo,
				hi,
				rows,
				bytes,
				blocks = (int64_t) e->header_blk - e->reserved + 1,
				chunk = sq_store_chunk_bytes(vt->st);

	sq_store_seg_rows(vt->st, e, &lo, &hi);
	if (!sq_store_rows_between(vt->st, lo, hi, &rows, &bytes))
		BAD("cannot read the chunks of segment %llu", (unsigned long long) e->gen);
	if (rows != (blocks * BLCKSZ + chunk - 1) / chunk || bytes != blocks * BLCKSZ)
		BAD("segment %llu has %lld chunk rows of %lld bytes, the manifest says %lld blocks", (unsigned long long) e->gen,
			(long long) rows, (long long) bytes, (long long) blocks);
	return rows;
}

/* Compare the ordered keys of all segments with the stored text. */
static void
check_content(SqVtab *vt, uint64 live)
{
	SqSearchCall call;
	SqSearch   *search = NULL;
	SqFailure	failure = {0};
	sqlite3_stmt *c = source_stmt(vt, SRC_IDS, 0);
	uint64		missing = 0;
	int64_t		first = 0, n = 0;
	bool		more = sqlite3_step(c) == SQLITE_ROW;

	sq_search_call(vt, NULL, 0, &call);
	for (SiftKey key = sq_search_cursor(&search, &call, NULL, &failure); key;
		 key = sq_search_cursor(&search, NULL, NULL, &failure))
	{
		int64_t		id = sq_key_rowid(key);

		while (more && sqlite3_column_int64(c, 0) < id)
		{
			n++;
			more = sqlite3_step(c) == SQLITE_ROW;
		}
		if (more && sqlite3_column_int64(c, 0) == id)
		{
			n++;
			more = sqlite3_step(c) == SQLITE_ROW;
		}
		else if (missing++ == 0)
			first = id;
	}
	while (more)
	{
		n++;
		more = sqlite3_step(c) == SQLITE_ROW;
	}
	sqlite3_finalize(c);
	sq_search_cursor(&search, NULL, NULL, NULL);
	sq_failure_check(&failure);
	if (missing)
		BAD("%llu indexed documents are not in the text (first: rowid %lld)", (unsigned long long) missing, (long long) first);
	if (n != (int64_t) live)
		BAD("the text has %lld documents, the index %llu", (long long) n, (unsigned long long) live);
}

extern uint64 sq_verify_segment(const SqSnapshot *view, const SiftSegEntry *entry, const SqOptions *opts, SqFailure *failure);

/* The manifest, every segment, the chunk rows and (deep) the text: what the engine reads must be what was written */
static void
integrity_check(SqVtab *vt, bool deep)
{
	const SqDirectory *dir = sq_store_dir(vt->st);
	uint64		live = 0;
	int64_t		rows = 0;
	SqSnapshot	view;
	SqFailure	failure = {0};

	sq_vt_flush(vt, false);
	view = sq_snapshot(vt->st);
	for (int i = 0; i < dir->nsegs; i++)
	{
		rows += check_rows(vt, &dir->segs[i]);
		live += sq_verify_segment(&view, &dir->segs[i], &vt->opts, &failure);
		sq_failure_check(&failure);
		if (dir->segs[i].gen >= vt->st->next_gen || dir->segs[i].header_blk >= sq_store_hw(vt->st))
			BAD("segment %llu is past the high-water mark", (unsigned long long) dir->segs[i].gen);
	}
	if (sq_store_rows_total(vt->st) != rows)
		BAD("the chunk table has %lld rows, the segments account for %lld", (long long) sq_store_rows_total(vt->st),
			(long long) rows);
	if (deep && vt->content != SQ_CONTENT_NONE)
		check_content(vt, live);
}

/* ---------- commands ---------- */

static int64_t
arg_int(sqlite3_value *v, int64_t dflt)
{
	return sqlite3_value_type(v) == SQLITE_NULL ? dflt : sqlite3_value_int64(v);
}

static void
remove_by_command(SqVtab *vt, sqlite3_value *rowid)
{
	if (vt->content == SQ_CONTENT_INTERNAL)
		elog(ERROR, "sift: 'delete' is for tables with external or no content; use DELETE FROM");
	if (sqlite3_value_type(rowid) == SQLITE_NULL)
		elog(ERROR, "sift: 'delete' needs the rowid");
	index_remove(vt, sqlite3_value_int64(rowid));
}

static void
delete_all(SqVtab *vt)
{
	clear_index(vt);
	if (vt->content == SQ_CONTENT_INTERNAL)
	{
		char	   *t = shadow(vt, "content"),
				   *sql = sqlite3_mprintf("DELETE FROM %s", t);

		sqlite3_exec(vt->db, sql, NULL, NULL, NULL);
		sqlite3_free(sql);
		sqlite3_free(t);
	}
}

static void
setting(SqVtab *vt, const char *cmd, sqlite3_value *arg)
{
	int64_t		n = arg_int(arg, -1);

	if (!sq_setting_ok(cmd, n))
		elog(ERROR, "sift: '%s' does not accept %lld in the rank column", cmd, (long long) n);
	if (strcmp(cmd, "cache-size") == 0)
	{
		sq_store_set_cache(vt->st, n);
		vt->cache_kib = n;
	}
	else if (strcmp(cmd, "parallel") == 0)
		vt->parallel = n;
	else if (strcmp(cmd, "automerge") == 0)
	{
		vt->automerge = n;
		sq_store_config_set(vt->st, cmd, n);
	}
	else
	{
		vt->pending_postings = n;
		sq_store_config_set(vt->st, cmd, n);
	}
}

static void
command(SqVtab *vt, const char *cmd, sqlite3_value *arg, sqlite3_value *rowid)
{
	if (strcmp(cmd, "merge") == 0)
	{
		int64_t		steps = arg_int(arg, 0);

		sq_vt_flush(vt, false);
		merge_steps(vt, steps > 0 ? steps : INT64_MAX);
	}
	else if (strcmp(cmd, "optimize") == 0)
	{
		sq_vt_flush(vt, false);
		if (sq_store_dir(vt->st)->nsegs > 1 || any_dirty(vt))
			optimize(vt);
	}
	else if (strcmp(cmd, "flush") == 0)
		sq_vt_flush(vt, true);
	else if (strcmp(cmd, "rebuild") == 0)
		rebuild(vt);
	else if (strcmp(cmd, "integrity-check") == 0)
		integrity_check(vt, arg_int(arg, 0) != 0);
	else if (strcmp(cmd, "delete") == 0)
		remove_by_command(vt, rowid);
	else if (strcmp(cmd, "delete-all") == 0)
		delete_all(vt);
	else if (strcmp(cmd, "cache-size") == 0 || strcmp(cmd, "parallel") == 0 || strcmp(cmd, "automerge") == 0 ||
			 strcmp(cmd, "pending-postings") == 0)
		setting(vt, cmd, arg);
	else if (strcmp(cmd, "x-fault") == 0)
		sq_store_set_fault(vt->st, (int) (arg_int(arg, 0) / 1000000), arg_int(arg, 0) % 1000000);
	else
		elog(ERROR, "sift: unknown command \"%s\"", cmd);
}

static void
insert_doc(SqVtab *vt, sqlite3_int64 oldid, sqlite3_value *newid, sqlite3_value **cols, sqlite3_int64 *rowid)
{
	if (vt->content == SQ_CONTENT_INTERNAL)
		content_write(vt, oldid, newid, cols, rowid);
	else if (sqlite3_value_type(newid) == SQLITE_NULL)
		elog(ERROR, "sift: a table with external or no content needs a rowid");
	else
		*rowid = sqlite3_value_int64(newid);
	check_rowid(*rowid);
	index_doc(vt, *rowid, cols);
}

/* INSERT OR REPLACE with a rowid that exists: the old document goes first */
static void
replace_existing(SqVtab *vt, sqlite3_value *newid)
{
	if (sqlite3_vtab_on_conflict(vt->db) != SQLITE_REPLACE || sqlite3_value_type(newid) == SQLITE_NULL)
		return;
	index_remove(vt, sqlite3_value_int64(newid));
	if (vt->content == SQ_CONTENT_INTERNAL)
		content_delete(vt, sqlite3_value_int64(newid));
}

int
sqUpdate(sqlite3_vtab *pVtab, int argc, sqlite3_value **argv, sqlite3_int64 *pRowid)
{
	SqVtab	   *vt = (SqVtab *) pVtab;
	TRY_BEGIN(vt)
	{
		int			nc = vt->ncols;

		if (argc == 1)
		{
			index_remove(vt, sqlite3_value_int64(argv[0]));
			if (vt->content == SQ_CONTENT_INTERNAL)
				content_delete(vt, sqlite3_value_int64(argv[0]));
		}
		else if (sqlite3_value_type(argv[2 + nc]) != SQLITE_NULL)
			command(vt, (const char *) sqlite3_value_text(argv[2 + nc]), argv[3 + nc], argv[1]);
		else
		{
			sqlite3_int64 oldid = sqlite3_value_type(argv[0]) == SQLITE_NULL ? -1 : sqlite3_value_int64(argv[0]);

			if (oldid >= 0)
				index_remove(vt, oldid);
			else
				replace_existing(vt, argv[1]);
			if (sqlite3_value_type(argv[1]) != SQLITE_NULL)
				check_rowid(sqlite3_value_int64(argv[1]));
			insert_doc(vt, oldid, argv[1], argv + 2, pRowid);
		}
	}
	TRY_END(vt)
}
