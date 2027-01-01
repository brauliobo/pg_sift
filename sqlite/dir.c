#include "store_int.h"

SQLITE_EXTENSION_INIT3

/* ---------- directory ---------- */

BlockNumber
sq_store_hw(const SqStore *st)
{
	return st->hw;
}

void
sq_store_content(const SqStore *st, uint64 content[2])
{
	content[0] = (uint64) st->serial << 32 | st->epoch;
	content[1] = (uint64) st->dir->version << 32 | st->lversion;
}

const SqDirectory *
sq_store_dir(const SqStore *st)
{
	return st->dir;
}

static void
load_config(SqStore *st)
{
	int64_t		format = sq_store_config_get(st, "format", 0),
				chunk = sq_store_config_get(st, "chunk", 0);

	if (format != SQ_STORE_FORMAT)
		elog(ERROR, "sift: table \"%s\" has storage format %lld, this build reads %d", st->name, (long long) format,
			 SQ_STORE_FORMAT);
	if (!chunk_size_ok(chunk))
		elog(ERROR, "sift: table \"%s\" has an invalid chunk size %lld", st->name, (long long) chunk);
	if (chunk != st->chunk_bytes)
	{
		cache_free(st->cache);
		st->cache = NULL;
		set_geometry(st, chunk);
	}
}

static void
load_meta(SqStore *st, uint32 *version)
{
	sqlite3_stmt *q = prep(st, NULL, "SELECT version, lversion, hw, next_gen FROM %z", "meta");

	if (sqlite3_step(q) != SQLITE_ROW)
	{
		sqlite3_finalize(q);
		elog(ERROR, "sift: table \"%s\" has no metadata row", st->name);
	}
	*version = sqlite3_column_int(q, 0);
	st->lversion = sqlite3_column_int(q, 1);
	st->hw = (BlockNumber) sqlite3_column_int64(q, 2);
	st->next_gen = sqlite3_column_int64(q, 3);
	sqlite3_finalize(q);
}

static void
load_segs(SqStore *st)
{
	sqlite3_stmt *q = prep(st, NULL, "SELECT gen, header_blk, first_blk, sb_lo, sb_hi, ndocs, sum_dl, bytes, flags FROM %z ORDER BY gen", "segs");
	SqDirectory *d = st->dir;

	d->nsegs = 0;
	d->ndocs = 0;
	while (sqlite3_step(q) == SQLITE_ROW)
	{
		SiftSegEntry *e = &d->segs[d->nsegs];

		if (d->nsegs == SIFT_DIR_POLICY_MAX)
		{
			sqlite3_finalize(q);
			elog(ERROR, "sift: more than %d segments", SIFT_DIR_POLICY_MAX);
		}
		memset(e, 0, sizeof(*e));
		e->gen = sqlite3_column_int64(q, 0);
		e->kind = SIFT_SEG_IMMUTABLE;
		e->format = SIFT_WRITE_SEGFMT;
		e->header_blk = sqlite3_column_int64(q, 1);
		e->reserved = sqlite3_column_int64(q, 2);
		e->sb_lo = sqlite3_column_int64(q, 3);
		e->sb_hi = sqlite3_column_int64(q, 4);
		e->ndocs = sqlite3_column_int64(q, 5);
		e->sum_dl = sqlite3_column_int64(q, 6);
		e->bytes = sqlite3_column_int64(q, 7);
		e->flags = sqlite3_column_int(q, 8);
		d->ndocs += e->ndocs;
		d->nsegs++;
	}
	sqlite3_finalize(q);
}

/* The committed (or own uncommitted) versions of the manifest and of the LIVE pages */
static bool
versions_moved(SqStore *st)
{
	sqlite3_stmt *q = prep(st, &st->ver, "SELECT version, lversion FROM %z", "meta");
	int			rc = sqlite3_step(q);
	bool		moved = true;

	if (rc == SQLITE_ROW)
		moved = (uint32) sqlite3_column_int(q, 0) != st->dir->version || (uint32) sqlite3_column_int(q, 1) != st->lversion;
	sqlite3_reset(q);
	if (rc != SQLITE_ROW)
		elog(ERROR, "sift: cannot read the metadata of \"%s\": %s", st->name, sqlite3_errmsg(st->db));
	return moved;
}

/*
 * Another connection's commit adds and retires whole segments, whose chunks are immutable and numbered for good, so
 * the cache stays; only an edit of LIVE pages (lversion) or a rollback of ours makes cached chunks untrustworthy.
 */
bool
sq_store_refresh(SqStore *st, bool changed_only)
{
	uint32		version,
				lversion = st->lversion;

	if (changed_only && st->dir->version != 0 && !versions_moved(st))
		return false;
	if (!changed_only)
		load_config(st);
	load_meta(st, &version);
	load_segs(st);
	st->dir->version = version;
	if (!changed_only || st->lversion != lversion)
		sq_store_invalidate(st, true);
	return true;
}

/* final: the transaction is over; else a savepoint was rolled back and what came before it may still be undone */
void
sq_store_rollback(SqStore *st, bool final)
{
	if (!st->changed)
		return;
	st->changed = !final;
	close_blobs(st);
	st->dir->version = 0;
	sq_store_refresh(st, false);
}

void
sq_store_commit(SqStore *st)
{
	st->changed = false;
	close_blobs(st);
}

void
persist_meta(SqStore *st, bool live)
{
	sq_exec_sql(st, sqlite3_mprintf("UPDATE %z SET version = version + 1, lversion = lversion + %d, hw = %u, next_gen = %llu", tbl(st, "meta"),
									  live, st->hw, (unsigned long long) st->next_gen));
	st->dir->version++;
	st->lversion += live;
	st->changed = true;
}

void
sq_store_publish(SqStore *st, const SiftSegEntry *e)
{
	SqDirectory *d = st->dir;

	sq_exec_sql(st, sqlite3_mprintf("INSERT INTO %z VALUES(%llu, %u, %u, %u, %u, %llu, %llu, %llu, %u)", tbl(st, "segs"),
									  (unsigned long long) e->gen, e->header_blk, e->reserved, e->sb_lo, e->sb_hi,
									  (unsigned long long) e->ndocs, (unsigned long long) e->sum_dl,
									  (unsigned long long) e->bytes, e->flags));
	if (d->nsegs == SIFT_DIR_POLICY_MAX)
		elog(ERROR, "sift: more than %d segments", SIFT_DIR_POLICY_MAX);
	d->segs[d->nsegs++] = *e;
	d->ndocs += e->ndocs;
	persist_meta(st, false);
}

void
sq_store_seg_rows(const SqStore *st, const SiftSegEntry *e, int64_t *lo, int64_t *hi)
{
	*lo = (int64_t) (e->reserved / st->P) * st->R;
	*hi = (int64_t) (e->header_blk / st->P) * st->R + st->R - 1;
}

/* Under auto_vacuum=INCREMENTAL the pages the rows of a retired segment freed go back to the file's end (and to the system) now, not at the next full VACUUM */
static void
return_free_pages(SqStore *st)
{
	char	   *sql = sqlite3_mprintf("PRAGMA \"%w\".auto_vacuum", st->schema);
	sqlite3_stmt *q;
	bool		incremental = false;

	if (sqlite3_prepare_v2(st->db, sql, -1, &q, NULL) == SQLITE_OK)
		incremental = sqlite3_step(q) == SQLITE_ROW && sqlite3_column_int(q, 0) == 2;
	sqlite3_finalize(q);
	sqlite3_free(sql);
	if (!incremental)
		return;
	sql = sqlite3_mprintf("PRAGMA \"%w\".incremental_vacuum", st->schema);
	sq_exec_sql(st, sql);
}

int
sq_store_seg_index(const SqStore *st, uint64 gen)
{
	const SqDirectory *d = st->dir;
	int			i = 0;

	while (i < d->nsegs && d->segs[i].gen != gen)
		i++;
	if (i == d->nsegs)
		elog(ERROR, "sift: segment %llu is not in the directory", (unsigned long long) gen);
	return i;
}

void
sq_store_retire(SqStore *st, uint64 gen)
{
	SqDirectory *d = st->dir;
	int			i = sq_store_seg_index(st, gen);
	int64_t		lo,
				hi;

	sq_store_seg_rows(st, &d->segs[i], &lo, &hi);
	close_blobs(st);
	sq_exec_sql(st, sqlite3_mprintf("DELETE FROM %z WHERE id BETWEEN %lld AND %lld", tbl(st, "chunks"), (long long) lo, (long long) hi));
	for (uint32 u = d->segs[i].reserved / st->P; u <= d->segs[i].header_blk / st->P; u++)
		cache_drop_unit(st, u);
	sq_exec_sql(st, sqlite3_mprintf("DELETE FROM %z WHERE gen = %llu", tbl(st, "segs"), (unsigned long long) gen));
	d->ndocs -= d->segs[i].ndocs;
	memmove(&d->segs[i], &d->segs[i + 1], (d->nsegs - i - 1) * sizeof(SiftSegEntry));
	d->nsegs--;
	/* STOR[STOR-PORT-02]: reset monotonic hw=2 when nsegs==0 + incremental_vacuum hint after retire/rebuild */
	if (d->nsegs == 0)
		st->hw = 2;
	return_free_pages(st);
	persist_meta(st, false);
}

void
sq_store_set_flags(SqStore *st, uint64 gen, uint16 flags)
{
	sq_exec_sql(st, sqlite3_mprintf("UPDATE %z SET flags = %u WHERE gen = %llu", tbl(st, "segs"), flags, (unsigned long long) gen));
	for (int i = 0; i < st->dir->nsegs; i++)
		if (st->dir->segs[i].gen == gen)
			st->dir->segs[i].flags = flags;
	persist_meta(st, false);
}
