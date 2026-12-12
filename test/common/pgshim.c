/*
 * pgshim.c - the backend symbols the sources under test need, for the standalone harnesses (pgshim.h). ereport(ERROR) longjmps to
 * pgshim_try() when armed and aborts otherwise.
 */
#include "postgres.h"

#include <sched.h>
#include <setjmp.h>
#include <stdarg.h>
#include <fcntl.h>
#include <stdio.h>
#include <unistd.h>

#include "access/transam.h"
#include "access/xact.h"
#include "commands/vacuum.h"
#include "common/int.h"
#include "common/logging.h"
#include "lib/stringinfo.h"
#include "mb/pg_wchar.h"
#include "miscadmin.h"
#include "storage/buffile.h"
#include "storage/ipc.h"
#include "storage/spin.h"

#include "bm25/analyze/analyze.h"
#include "core/cachebudget.h"
#include "core/damage.h"
#include "core/dispatch.h"
#include "core/f2/fsm/fsm.h"
#include "core/sift.h"
#include "core/xlog.h"
#include "pgshim.h"

uint64 sift_xlog_pages_written;

MemoryContext CurrentMemoryContext = (MemoryContext) 1;

/* No cancel arrives here: a test of one defines both */
__attribute__((weak)) volatile sig_atomic_t InterruptPending = false;

__attribute__((weak)) void
ProcessInterrupts(void)
{
}

__attribute__((weak)) void
vacuum_delay_point(bool is_analyze)
{
	(void) is_analyze;
}

/* A test runs in a transaction that never aborts: the files it closes are its own */
__attribute__((weak)) bool
IsTransactionState(void)
{
	return true;
}

void
sift_xact_touch(void)
{
}

__attribute__((weak)) int
sift_xact_callback(XactCallback fn, void *arg)
{
	return 0;
}

__attribute__((weak)) void
sift_subxact_callback(SubXactCallback fn, void *arg)
{
}

__attribute__((weak)) void
sift_syscache_register(int cacheid, SyscacheCallbackFunction fn, Datum arg)
{
}

void
sift_cache_delete_context(MemoryContext cx)
{
	MemoryContextDelete(cx);
}

/* No backend exits under a test: what would run at the exit is not registered (a test of one defines it) */
__attribute__((weak)) void
sift_shm_register_before_exit(pg_on_exit_callback fn, Datum arg)
{
}

__attribute__((weak)) void
sift_fsm_track_alloc(Relation rel pg_attribute_unused())
{
}

/* The workspaces of the codec contexts (col/compress.c) live as long as the backend's caches: a reset of the test keeps them */
static char codec_context;

MemoryContext
sift_host_codec_context(void)
{
	return (MemoryContext) &codec_context;
}

void
sift_cache_free(void *ptr)
{
	pfree(ptr);
}

typedef struct Chunk
{
	struct Chunk *prev,
			   *next;
	size_t		size;
	size_t		off;			/* of the chunk header from the block (aligned allocations) */
} Chunk;

static Chunk arena = {&arena, &arena, 0, 0};
static Chunk kept = {&kept, &kept, 0, 0};	/* the chunks pgshim_keep made permanent, never freed at a reset */
static MemoryContextCallback *reset_cbs;
static size_t live;
static size_t peak_baseline;
static size_t peak_live;

#define MAX_LIVE ((size_t) 3 << 30)	/* the "server" is out of memory beyond this */

static void *
chunk_alloc(size_t size, size_t align, int flags)
{
	static bool registered;
	Chunk    *c;
	size_t		hdr = align > sizeof(Chunk) ? align : sizeof(Chunk);
	uint8	   *base;

	if (!registered)
	{
		registered = true;
		atexit(pgshim_reset);
	}
	if (size > MaxAllocSize && !(flags & MCXT_ALLOC_HUGE))
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("invalid memory alloc request size %zu", size)));
	size_t		al = align > 16 ? align : 16;

	if (size > MAX_LIVE || live + size > MAX_LIVE || !(base = aligned_alloc(al, (hdr + size + al - 1) & ~(al - 1))))
	{
		if (flags & MCXT_ALLOC_NO_OOM)
			return NULL;
		ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("out of memory: request of %zu bytes", size)));
	}
	c = (Chunk *) (base + hdr) - 1;
	c->size = size;
	c->off = hdr;
	c->next = arena.next;
	c->prev = &arena;
	arena.next->prev = c;
	arena.next = c;
	live += size;
	peak_live = Max(peak_live, live);
	if (flags & MCXT_ALLOC_ZERO)
		memset(c + 1, 0, size);
	return c + 1;
}

static void
chunk_free(void *p)
{
	Chunk    *c = (Chunk *) p - 1;

	c->prev->next = c->next;
	c->next->prev = c->prev;
	live -= c->size;
	free((uint8 *) p - c->off);
}

void
pgshim_keep(void)
{
	reset_cbs = NULL;
	if (arena.next == &arena)
		return;
	arena.next->prev = kept.prev;
	kept.prev->next = arena.next;
	arena.prev->next = &kept;
	kept.prev = arena.prev;
	arena.next = arena.prev = &arena;
}

size_t
pgshim_live_bytes(void)
{
	size_t		n = 0;

	for (Chunk *c = arena.next; c != &arena; c = c->next)
		n += c->size;
	return n;
}

void
pgshim_reset_peak_bytes(void)
{
	peak_baseline = peak_live = live;
}

size_t
pgshim_peak_bytes(void)
{
	return peak_live - peak_baseline;
}

void
pgshim_reset(void)
{
	while (reset_cbs)
	{
		MemoryContextCallback *cb = reset_cbs;

		reset_cbs = cb->next;
		cb->func(cb->arg);
	}
	while (arena.next != &arena)
		chunk_free(arena.next + 1);
}

void *
MemoryContextAllocExtended(MemoryContext c, Size n, int flags)
{
	Chunk	   *k;
	void	   *p = chunk_alloc(n, 16, flags);

	if (p == NULL || c != (MemoryContext) &codec_context)
		return p;
	k = (Chunk *) p - 1;
	k->prev->next = k->next;
	k->next->prev = k->prev;
	k->next = k->prev = k;
	return p;
}

void *
MemoryContextAlloc(MemoryContext c, Size n)
{
	return chunk_alloc(n, 16, 0);
}

void *
MemoryContextAllocZero(MemoryContext c, Size n)
{
	return chunk_alloc(n, 16, MCXT_ALLOC_ZERO);
}

void *
MemoryContextAllocHuge(MemoryContext c, Size n)
{
	return chunk_alloc(n, 16, MCXT_ALLOC_HUGE);
}

void *
MemoryContextAllocAligned(MemoryContext c, Size n, Size align, int flags)
{
	return chunk_alloc(n, align, flags);
}

static void *
chunk_realloc(void *p, Size n, int flags)
{
	void	   *q = chunk_alloc(n, 16, flags);
	size_t		old = ((Chunk *) p - 1)->size;

	if (q == NULL)
		return NULL;
	memcpy(q, p, Min(old, n));
	chunk_free(p);
	return q;
}

static Size
mul_size_checked(Size a, Size b)
{
	Size		size;

	if (pg_mul_size_overflow(a, b, &size))
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("allocation size overflow")));
	return size;
}

__attribute__((weak)) Size
add_size(Size a, Size b)
{
	Size		size;

	if (pg_add_size_overflow(a, b, &size))
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("allocation size overflow")));
	return size;
}

Size
mul_size(Size a, Size b)
{
	return mul_size_checked(a, b);
}

__attribute__((weak)) void *
palloc_mul(Size a, Size b)
{
	return chunk_alloc(mul_size_checked(a, b), 16, 0);
}

void *
palloc0_mul(Size a, Size b)
{
	return chunk_alloc(mul_size_checked(a, b), 16, MCXT_ALLOC_ZERO);
}

__attribute__((weak)) void *
palloc_mul_extended(Size a, Size b, int flags)
{
	return chunk_alloc(mul_size_checked(a, b), 16, flags);
}

void *
palloc_extended(Size n, int flags)
{
	return chunk_alloc(n, 16, flags);
}

__attribute__((weak)) void *
palloc_aligned(Size n, Size align, int flags)
{
	return chunk_alloc(n, align, flags);
}

void *
palloc(Size n)
{
	return chunk_alloc(n, 16, 0);
}

void *
palloc0(Size n)
{
	return chunk_alloc(n, 16, MCXT_ALLOC_ZERO);
}

void *
repalloc(void *p, Size n)
{
	return chunk_realloc(p, n, 0);
}

void *
repalloc_huge(void *p, Size n)
{
	return chunk_realloc(p, n, MCXT_ALLOC_HUGE);
}

__attribute__((weak)) void *
repalloc_extended(void *p, Size n, int flags)
{
	return chunk_realloc(p, n, flags);
}

__attribute__((weak)) void *
repalloc0(void *p, Size oldsize, Size size)
{
	void	   *q;

	if (unlikely(oldsize > size))
		ereport(ERROR, (errcode(ERRCODE_INTERNAL_ERROR), errmsg_internal("invalid repalloc0 call: oldsize %zu, new size %zu", oldsize, size)));
	q = chunk_realloc(p, size, 0);
	if (size > oldsize)
		memset((char *) q + oldsize, 0, size - oldsize);
	return q;
}

__attribute__((weak)) void *
repalloc_mul(void *p, Size a, Size b)
{
	return chunk_realloc(p, mul_size_checked(a, b), 0);
}

__attribute__((weak)) void *
repalloc_mul_extended(void *p, Size a, Size b, int flags)
{
	return chunk_realloc(p, mul_size_checked(a, b), flags);
}

void
pfree(void *p)
{
	chunk_free(p);
}

char *
pstrdup(const char *s)
{
	return strcpy(palloc(strlen(s) + 1), s);
}

char *
pnstrdup(const char *s, Size n)
{
	char	   *r = palloc(n + 1);

	memcpy(r, s, n);
	r[n] = '\0';
	return r;
}

MemoryContext
AllocSetContextCreateInternal(MemoryContext parent, const char *name, Size a, Size b, Size c)
{
	return (MemoryContext) 1;
}

__attribute__((weak)) Size
MemoryContextMemAllocated(MemoryContext c, bool recurse)
{
	return live;
}

__attribute__((weak)) MemoryContext
GenerationContextCreate(MemoryContext parent, const char *name, Size minContextSize, Size initBlockSize, Size maxBlockSize)
{
	(void) parent;
	(void) name;
	(void) minContextSize;
	(void) initBlockSize;
	(void) maxBlockSize;
	return (MemoryContext) 1;
}

__attribute__((weak)) MemoryContext
SlabContextCreate(MemoryContext parent, const char *name, Size blockSize, Size chunkSize)
{
	return (MemoryContext) 1;
}

void
MemoryContextDelete(MemoryContext c)
{
}

void
MemoryContextReset(MemoryContext c)
{
}

__attribute__((weak)) void
MemoryContextRegisterResetCallback(MemoryContext context, MemoryContextCallback *cb)
{
	(void) context;
	cb->next = reset_cbs;
	reset_cbs = cb;
}

void
initStringInfo(StringInfo s)
{
	s->maxlen = 1024;
	s->data = palloc(s->maxlen);
	s->len = 0;
	s->cursor = 0;
	s->data[0] = '\0';
}

void
resetStringInfo(StringInfo s)
{
	s->len = 0;
	s->cursor = 0;
	s->data[0] = '\0';
}

void
enlargeStringInfo(StringInfo s, int needed)
{
	if (needed < 0 || (Size) needed >= MaxAllocSize - (Size) s->len)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("string buffer too large")));
	if (s->len + needed + 1 <= s->maxlen)
		return;
	while (s->len + needed + 1 > s->maxlen)
		s->maxlen = (int) Min((Size) s->maxlen * 2, MaxAllocSize);
	s->data = repalloc(s->data, s->maxlen);
}

void
appendBinaryStringInfo(StringInfo s, const void *d, int n)
{
	enlargeStringInfo(s, n);
	memcpy(s->data + s->len, d, n);
	s->len += n;
	s->data[s->len] = '\0';
}

void
appendStringInfoString(StringInfo s, const char *str)
{
	appendBinaryStringInfo(s, str, (int) strlen(str));
}

void
appendStringInfoChar(StringInfo s, char c)
{
	appendBinaryStringInfo(s, &c, 1);
}

void
appendStringInfo(StringInfo s, const char *fmt,...)
{
	char		buf[256];
	va_list		ap;

	va_start(ap, fmt);
	vsnprintf(buf, sizeof(buf), fmt, ap);
	va_end(ap);
	appendStringInfoString(s, buf);
}

static jmp_buf try_jmp;
static bool armed;
static bool invariant_try;
static const char *invariant_substr;
void		(*pgshim_error_hook) (void);
int			pgshim_sqlstate;
char		pgshim_errmsg[512];
char pgshim_errhint[512];
char		pgshim_errloc[128];

bool
errstart(int elevel, const char *domain)
{
	pgshim_sqlstate = 0;
	pgshim_errhint[0] = '\0';
	return elevel >= ERROR;
}

bool
errstart_cold(int elevel, const char *domain)
{
	return errstart(elevel, domain);
}

int
errcode(int sqlerrcode)
{
	pgshim_sqlstate = sqlerrcode;
	return 0;
}

static int
set_msg(const char *fmt, va_list ap)
{
	vsnprintf(pgshim_errmsg, sizeof(pgshim_errmsg), fmt, ap);
	return 0;
}

int
errmsg(const char *fmt,...)
{
	va_list		ap;

	va_start(ap, fmt);
	set_msg(fmt, ap);
	va_end(ap);
	return 0;
}

int
errmsg_internal(const char *fmt,...)
{
	va_list		ap;

	va_start(ap, fmt);
	set_msg(fmt, ap);
	va_end(ap);
	return 0;
}

int
errdetail(const char *fmt,...)
{
	return 0;
}

int
errdetail_internal(const char *fmt,...)
{
	return 0;
}

int
errhint(const char *fmt,...)
{
	va_list		ap;

	va_start(ap, fmt);
	vsnprintf(pgshim_errhint, sizeof(pgshim_errhint), fmt, ap);
	va_end(ap);
	return 0;
}

void
errfinish(const char *filename, int lineno, const char *funcname)
{
	if (pgshim_error_hook != NULL)
		pgshim_error_hook();
	if (!armed)
	{
		fprintf(stderr, "ereport(ERROR) outside pgshim_try at %s:%d: %s\n", filename, lineno, pgshim_errmsg);
		abort();
	}
	snprintf(pgshim_errloc, sizeof(pgshim_errloc), "%s:%d %s", filename, lineno, funcname);
	armed = false;
	_longjmp(try_jmp, 1);
}

void
ReThrowError(ErrorData *edata)
{
	pgshim_sqlstate = edata->sqlerrcode;
	strlcpy(pgshim_errmsg, edata->message, sizeof(pgshim_errmsg));
	errfinish(edata->filename, edata->lineno, edata->funcname);
	pg_unreachable();
}

bool
pgshim_try(void (*fn) (void *), void *arg)
{
	if (_setjmp(try_jmp))
		return false;
	armed = true;
	fn(arg);
	armed = false;
	return true;
}

bool
pgshim_try_invariant(void (*fn) (void *), void *arg, const char *assert_substr)
{
	if (_setjmp(try_jmp))
	{
		invariant_try = false;
		invariant_substr = NULL;
		return false;
	}
	invariant_substr = assert_substr;
	invariant_try = true;
	armed = true;
	fn(arg);
	armed = false;
	invariant_try = false;
	invariant_substr = NULL;
	return true;
}

#ifdef USE_ASSERT_CHECKING
void
ExceptionalCondition(const char *conditionName, const char *fileName, int lineNumber)
{
	if (invariant_try && (invariant_substr == NULL || (conditionName != NULL && strstr(conditionName, invariant_substr) != NULL)))
	{
		strlcpy(pgshim_errmsg, conditionName != NULL ? conditionName : "Assert", sizeof(pgshim_errmsg));
		snprintf(pgshim_errloc, sizeof(pgshim_errloc), "%s:%d Assert", fileName, lineNumber);
		armed = false;
		invariant_try = false;
		invariant_substr = NULL;
		_longjmp(try_jmp, 1);
	}
	fprintf(stderr, "TRAP: failed Assert(\"%s\"), File: \"%s\", Line: %d\n", conditionName, fileName, lineNumber);
	abort();
}
#endif

#ifdef USE_INJECTION_POINTS
#include "utils/injection_point.h"
void
#if PG_VERSION_NUM >= 180000
InjectionPointRun(const char *name, void *arg)
#else
InjectionPointRun(const char *name)
#endif
{
	(void) name;
#if PG_VERSION_NUM >= 180000
	(void) arg;
#endif
}
#endif

int			pgshim_encoding = PG_UTF8;

void
pgshim_unreached(const char *what)
{
	fprintf(stderr, "%s reached: the harness links no storage layer\n", what);
	abort();
}

/* the frontend libpgcommon objects a test links (binaryheap.o) report here, not through its logging.o and the pg_malloc of fe_memutils.o that would
 * redefine the palloc family above */
void
pg_log_generic(enum pg_log_level level, enum pg_log_part part, const char *pg_restrict fmt, ...)
{
	va_list		ap;

	va_start(ap, fmt);
	vfprintf(stderr, fmt, ap);
	va_end(ap);
	fputc('\n', stderr);
	if (level >= PG_LOG_ERROR)
		abort();
}

#if PG_VERSION_NUM < 190000
/* the circular order of transam.c: the assertion of FullTransactionIdFromAllowableAt (transam.h) of a server built with assertions reads it */
bool
TransactionIdPrecedesOrEquals(TransactionId id1, TransactionId id2)
{
	if (!TransactionIdIsNormal(id1) || !TransactionIdIsNormal(id2))
		return id1 <= id2;
	return (int32) (id1 - id2) <= 0;
}
#endif

int
GetDatabaseEncoding(void)
{
	return pgshim_encoding;
}

const char *
GetDatabaseEncodingName(void)
{
	return pgshim_encoding == PG_UTF8 ? "UTF8" : "SQL_ASCII";
}

const SiftOptions *
sift_index_options(Relation index)
{
	pgshim_unreached("sift_index_options");
}

void
sift_index_fields(Relation index, const SiftOptions *opts, char *names)
{
	pgshim_unreached("sift_index_fields");
}

const char *
sift_options_stemmer(const SiftOptions *opts)
{
	pgshim_unreached("sift_options_stemmer");
}

SiftTsStem *
sift_ts_open(const char *config, MemoryContext mcxt)
{
	pgshim_unreached("sift_ts_open");
}

void
sift_ts_begin(SiftTsStem *ts)
{
	pgshim_unreached("sift_ts_begin");
}

int
sift_ts_stem(SiftTsStem *ts, char *w, int len)
{
	pgshim_unreached("sift_ts_stem");
}

const char *
sift_options_fields(const SiftOptions *opts)
{
	pgshim_unreached("sift_options_fields");
}

void
sift_damage_prepare(void)
{
}

int
sift_damage_report(Relation index)
{
	return 0;
}

int
s_lock(volatile slock_t *lock, const char *file, int line, const char *func)
{
	while (TAS_SPIN(lock))
		sched_yield();
	return 0;
}

struct BufFile
{
	FILE	   *fp;
	size_t		bytes_written;
};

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
	pgshim_bf_live++;
	return f;
}

BufFile *
BufFileCreateTemp(bool interXact)
{
	(void) interXact;
	pgshim_bf_creates++;
	return buffile_of(tmpfile(), "BufFileCreateTemp");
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

void
BufFileClose(BufFile *file)
{
	if (!file)
		return;
	if (pgshim_bf_live > 0)
		pgshim_bf_live--;
	if (pgshim_bf_bytes_live >= file->bytes_written)
		pgshim_bf_bytes_live -= file->bytes_written;
	else
		pgshim_bf_bytes_live = 0;
	fclose(file->fp);
	free(file);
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
