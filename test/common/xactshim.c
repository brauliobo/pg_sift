/*
 * xactshim.c - transaction ResourceOwner and BufFile/FileSet stand-ins for the standalone harnesses (pgshim.h).
 */
#include "postgres.h"

#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

#include "storage/buffile.h"
#include "utils/memutils.h"
#include "utils/resowner.h"

#include "pgshim.h"

__attribute__((weak)) ResourceOwner CurrentResourceOwner = NULL;
__attribute__((weak)) ResourceOwner TopTransactionResourceOwner = NULL;

typedef struct PgShimResEntry
{
	Datum		value;
	const ResourceOwnerDesc *kind;
} PgShimResEntry;

typedef struct PgShimResOwner
{
	PgShimResEntry *entries;
	size_t		len;
	size_t		cap;
} PgShimResOwner;

ResourceOwner
ResourceOwnerCreate(ResourceOwner parent, const char *name)
{
	PgShimResOwner *o = calloc(1, sizeof(*o));

	(void) parent;
	(void) name;
	if (o == NULL)
		abort();
	return (ResourceOwner) o;
}

void
ResourceOwnerEnlarge(ResourceOwner owner)
{
	PgShimResOwner *o = (PgShimResOwner *) owner;

	if (o == NULL || o->len < o->cap)
		return;
	size_t		ncap = o->cap ? o->cap * 2 : 16;
	PgShimResEntry *ne = realloc(o->entries, ncap * sizeof(*ne));

	if (ne == NULL)
		abort();
	o->entries = ne;
	o->cap = ncap;
}

void
ResourceOwnerRemember(ResourceOwner owner, Datum value, const ResourceOwnerDesc *kind)
{
	PgShimResOwner *o = (PgShimResOwner *) owner;

	if (o == NULL)
		return;
	ResourceOwnerEnlarge(owner);
	o->entries[o->len].value = value;
	o->entries[o->len].kind = kind;
	o->len++;
}

void
ResourceOwnerForget(ResourceOwner owner, Datum value, const ResourceOwnerDesc *kind)
{
	PgShimResOwner *o = (PgShimResOwner *) owner;

	if (o == NULL)
		return;
	for (size_t i = o->len; i > 0; i--)
	{
		if (o->entries[i - 1].value == value && o->entries[i - 1].kind == kind)
		{
			o->entries[i - 1] = o->entries[o->len - 1];
			o->len--;
			return;
		}
	}
}

void
ResourceOwnerRelease(ResourceOwner owner, ResourceReleasePhase phase, bool isCommit, bool isTopLevel)
{
	PgShimResOwner *o = (PgShimResOwner *) owner;

	(void) isCommit;
	(void) isTopLevel;
	if (o == NULL)
		return;
	for (size_t i = 0; i < o->len;)
	{
		if (o->entries[i].kind != NULL && o->entries[i].kind->release_phase == phase)
		{
			PgShimResEntry e = o->entries[i];

			o->entries[i] = o->entries[o->len - 1];
			o->len--;
			if (e.kind->ReleaseResource != NULL)
				e.kind->ReleaseResource(e.value);
		}
		else
			i++;
	}
}

void
ResourceOwnerDelete(ResourceOwner owner)
{
	PgShimResOwner *o = (PgShimResOwner *) owner;

	if (o == NULL)
		return;
	free(o->entries);
	free(o);
}

void
pgshim_xact_begin(void)
{
	ResourceOwner owner = ResourceOwnerCreate(NULL, "TopTransaction");

	TopTransactionResourceOwner = owner;
	CurrentResourceOwner = owner;
	TopTransactionContext = CurrentMemoryContext;
}

void
pgshim_xact_end(void)
{
	ResourceOwner owner = TopTransactionResourceOwner;

	if (owner != NULL)
	{
		ResourceOwnerRelease(owner, RESOURCE_RELEASE_BEFORE_LOCKS, true, true);
		ResourceOwnerRelease(owner, RESOURCE_RELEASE_LOCKS, true, true);
		ResourceOwnerRelease(owner, RESOURCE_RELEASE_AFTER_LOCKS, true, true);
		ResourceOwnerDelete(owner);
	}
	CurrentResourceOwner = NULL;
	TopTransactionResourceOwner = NULL;
}

/* BufFile & FileSet stand-ins */

struct BufFile
{
	FILE	   *fp;
	size_t		bytes_written;
	ResourceOwner owner;
};

static void pgshim_bf_release(Datum res);

static const ResourceOwnerDesc pgshim_bf_resowner_desc = {
	.name = "pgshim BufFile",
	.release_phase = RESOURCE_RELEASE_AFTER_LOCKS,
	.release_priority = RELEASE_PRIO_FILES,
	.ReleaseResource = pgshim_bf_release,
	.DebugPrint = NULL,
};

bool		pgshim_buffile_close_raises;
static size_t pgshim_bf_creates = 0;
static size_t pgshim_bf_bytes_written = 0;
static size_t pgshim_bf_live = 0;
static size_t pgshim_bf_bytes_live = 0;
static size_t pgshim_bf_peak_bytes_live = 0;

void
pgshim_buffile_reset_stats(void)
{
	pgshim_bf_creates = 0;
	pgshim_bf_bytes_written = 0;
	pgshim_bf_peak_bytes_live = pgshim_bf_bytes_live;
}

size_t
pgshim_buffile_creates(void)
{
	return pgshim_bf_creates;
}

size_t
pgshim_buffile_bytes_written(void)
{
	return pgshim_bf_bytes_written;
}

size_t
pgshim_buffile_live(void)
{
	return pgshim_bf_live;
}

size_t
pgshim_buffile_peak_bytes_live(void)
{
	return pgshim_bf_peak_bytes_live;
}

static BufFile *
buffile_of(FILE *fp, const char *what)
{
	BufFile    *f = malloc(sizeof(BufFile));

	if (!f || !fp)
		pgshim_unreached(what);
	f->fp = fp;
	f->bytes_written = 0;
	f->owner = NULL;
	pgshim_bf_live++;
	return f;
}

BufFile *
BufFileCreateTemp(bool interXact)
{
	BufFile    *f;

	(void) interXact;
	pgshim_bf_creates++;
	f = buffile_of(tmpfile(), "BufFileCreateTemp");
	if (CurrentResourceOwner != NULL)
	{
		ResourceOwnerEnlarge(CurrentResourceOwner);
		ResourceOwnerRemember(CurrentResourceOwner, PointerGetDatum(f), &pgshim_bf_resowner_desc);
		f->owner = CurrentResourceOwner;
	}
	return f;
}

/* The files of every FileSet live in one directory of the process, removed at exit */
static char pgshim_fs_dir[] = "/tmp/pgshim-fs-XXXXXX";

static void
fileset_rmdir(void)
{
	rmdir(pgshim_fs_dir);
}

static void
fileset_path(char *path, size_t len, const char *name)
{
	static bool made;

	if (!made && (made = mkdtemp(pgshim_fs_dir) != NULL))
		atexit(fileset_rmdir);
	if (!made)
		pgshim_unreached("mkdtemp");
	snprintf(path, len, "%s/%s", pgshim_fs_dir, name);
}

BufFile *
BufFileCreateFileSet(FileSet *fileset, const char *name)
{
	char		path[MAXPGPATH];

	fileset_path(path, sizeof(path), name);
	pgshim_bf_creates++;
	return buffile_of(fopen(path, "w+b"), "BufFileCreateFileSet");
}

BufFile *
BufFileOpenFileSet(FileSet *fileset, const char *name, int mode, bool missing_ok)
{
	char		path[MAXPGPATH];
	FILE	   *fp;

	fileset_path(path, sizeof(path), name);
	fp = fopen(path, mode == O_RDONLY ? "rb" : "r+b");
	if (fp == NULL && missing_ok)
		return NULL;
	return buffile_of(fp, "BufFileOpenFileSet");
}

void
BufFileExportFileSet(BufFile *file)
{
	if (fflush(file->fp) != 0)
		pgshim_unreached("BufFileExportFileSet");
}

void
BufFileDeleteFileSet(FileSet *fileset, const char *name, bool missing_ok)
{
	char		path[MAXPGPATH];

	fileset_path(path, sizeof(path), name);
	if (unlink(path) != 0 && !missing_ok)
		pgshim_unreached("BufFileDeleteFileSet");
}

static void
pgshim_bf_release(Datum res)
{
	BufFile    *file = (BufFile *) DatumGetPointer(res);

	file->owner = NULL;
	BufFileClose(file);
}

void
BufFileClose(BufFile *file)
{
	if (!file)
		return;
	if (file->owner != NULL)
	{
		ResourceOwnerForget(file->owner, PointerGetDatum(file), &pgshim_bf_resowner_desc);
		file->owner = NULL;
	}
	if (pgshim_bf_live > 0)
		pgshim_bf_live--;
	if (pgshim_bf_bytes_live >= file->bytes_written)
		pgshim_bf_bytes_live -= file->bytes_written;
	else
		pgshim_bf_bytes_live = 0;
	fclose(file->fp);
	free(file);
	if (pgshim_buffile_close_raises)
		ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("could not write to file")));
}

void
BufFileWrite(BufFile *file, const void *ptr, size_t size)
{
	if (size > 0 && fwrite(ptr, 1, size, file->fp) != size)
		pgshim_unreached("BufFileWrite");
	file->bytes_written += size;
	pgshim_bf_bytes_written += size;
	pgshim_bf_bytes_live += size;
	if (pgshim_bf_bytes_live > pgshim_bf_peak_bytes_live)
		pgshim_bf_peak_bytes_live = pgshim_bf_bytes_live;
}

void
BufFileReadExact(BufFile *file, void *ptr, size_t size)
{
	if (size > 0 && fread(ptr, 1, size, file->fp) != size)
		pgshim_unreached("BufFileReadExact");
}

size_t
BufFileRead(BufFile *file, void *ptr, size_t size)
{
	return size > 0 ? fread(ptr, 1, size, file->fp) : 0;
}

size_t
BufFileReadMaybeEOF(BufFile *file, void *ptr, size_t size, bool eofOK)
{
	const size_t got = size > 0 ? fread(ptr, 1, size, file->fp) : 0;

	if (got != size && !(eofOK && got == 0))
		pgshim_unreached("BufFileReadMaybeEOF");
	return got;
}

int
BufFileSeek(BufFile *file, int fileno, off_t offset, int whence)
{
	if (fileno != 0)
		pgshim_unreached("BufFileSeek");
	return fseeko(file->fp, offset, whence);
}

void
BufFileTell(BufFile *file, int *fileno, off_t *offset)
{
	*fileno = 0;
	*offset = ftello(file->fp);
}

int
BufFileSeekBlock(BufFile *file, int64 blknum)
{
	return fseeko(file->fp, (off_t) blknum * BLCKSZ, SEEK_SET);
}
