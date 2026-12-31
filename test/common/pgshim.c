/*
 * pgshim.c - the backend symbols the sources under test need, for the standalone harnesses (pgshim.h). ereport(ERROR) longjmps to
 * pgshim_try() when armed and aborts otherwise.
 */
#include "postgres.h"

#include <sched.h>
#include <setjmp.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/mman.h>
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
#include "storage/bufmgr.h"
#include "storage/dsm.h"
#include "storage/ipc.h"
#include "storage/lwlock.h"
#include "storage/spin.h"
#include "utils/resowner.h"
#include "utils/syscache.h"

#include "bm25/query/query.h"
#include "core/ffi.h"
#include "core/f2/meta.h"
#include "core/sift.h"
#include "core/span.h"
#include "pgshim.h"

uint64 sift_xlog_pages_written;

static MemoryContextData pgshim_top_mcxt;
MemoryContext CurrentMemoryContext = &pgshim_top_mcxt;
__attribute__((weak)) MemoryContext TopMemoryContext = &pgshim_top_mcxt;
__attribute__((weak)) MemoryContext ErrorContext = &pgshim_top_mcxt;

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

__attribute__((weak)) SubTransactionId
GetCurrentSubTransactionId(void)
{
	return TopSubTransactionId;
}

__attribute__((weak)) char *
get_namespace_name(Oid nspid)
{
	(void) nspid;
	return pstrdup("public");
}

__attribute__((weak)) void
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

/* No backend exits under a test: what would run at the exit is not registered (a test of one defines it) */
__attribute__((weak)) void
before_shmem_exit(pg_on_exit_callback fn, Datum arg)
{
	(void) fn;
	(void) arg;
}

__attribute__((weak)) void
sift_shm_register_before_exit(pg_on_exit_callback fn, Datum arg)
{
}

__attribute__((weak)) void
sift_progress_requests(uint64 count pg_attribute_unused())
{
}

__attribute__((weak)) void
sift_progress_page(void)
{
}

__attribute__((weak)) void
sift_progress_build_rows(uint32 rows pg_attribute_unused())
{
}

__attribute__((weak)) void
sift_progress_build_inputs(uint64 published pg_attribute_unused(), uint64 remaining pg_attribute_unused())
{
}

__attribute__((weak)) void
sift_progress_end_more(bool began pg_attribute_unused(), bool more pg_attribute_unused())
{
}

__attribute__((weak)) void
sift_progress_build_pages(uint32 pages pg_attribute_unused())
{
}

__attribute__((weak)) void
sift_progress_build_unit(void)
{
}

__attribute__((weak)) void
sift_progress_build_count(uint64 done pg_attribute_unused(), uint64 total pg_attribute_unused())
{
}

__attribute__((weak)) void
sift_progress_build_phase(const char *phase pg_attribute_unused(), uint64 total pg_attribute_unused())
{
}

__attribute__((weak)) void
sift_progress_build_mem(uint64 mem_bytes pg_attribute_unused(), uint64 mem_budget pg_attribute_unused(), uint64 spills pg_attribute_unused())
{
}

__attribute__((weak)) void
sift_fsm_track_alloc(Relation rel pg_attribute_unused())
{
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
destroyStringInfo(StringInfo s)
{
	pfree(s->data);
	pfree(s);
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
appendStringInfoSpaces(StringInfo s, int n)
{
	enlargeStringInfo(s, n);
	memset(s->data + s->len, ' ', n);
	s->len += n;
	s->data[s->len] = '\0';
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

static sigjmp_buf try_jmp;
static bool armed;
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

int
geterrcode(void)
{
	return pgshim_sqlstate;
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
	if (PG_exception_stack != NULL)
	{
		InterruptHoldoffCount = 0;
		siglongjmp(*PG_exception_stack, 1);
	}
	if (!armed)
	{
		fprintf(stderr, "ereport(ERROR) outside pgshim_try at %s:%d: %s\n", filename, lineno, pgshim_errmsg);
		abort();
	}
	snprintf(pgshim_errloc, sizeof(pgshim_errloc), "%s:%d %s",
			 filename ? filename : "", lineno, funcname ? funcname : "");
	armed = false;
	siglongjmp(try_jmp, 1);
}

void
ReThrowError(ErrorData *edata)
{
	pgshim_sqlstate = edata->sqlerrcode;
	strlcpy(pgshim_errmsg, edata->message, sizeof(pgshim_errmsg));
	errfinish(edata->filename, edata->lineno, edata->funcname);
	pg_unreachable();
}

__attribute__((weak)) void
pgshim_tsan_on_catch(void)
{
}

bool
pgshim_try(void (*fn) (void *), void *arg)
{
	if (sigsetjmp(try_jmp, 0))
	{
		pgshim_tsan_on_catch();
		return false;
	}
	armed = true;
	fn(arg);
	armed = false;
	return true;
}

#ifdef USE_ASSERT_CHECKING
static bool invariant_try;
static const char *invariant_substr;

bool
pgshim_try_invariant(void (*fn) (void *), void *arg, const char *assert_substr)
{
	bool		ok;

	invariant_substr = assert_substr;
	invariant_try = true;
	ok = pgshim_try(fn, arg);
	invariant_try = false;
	invariant_substr = NULL;
	return ok;
}

void
ExceptionalCondition(const char *conditionName, const char *fileName, int lineNumber)
{
	if (invariant_try && (invariant_substr == NULL || (conditionName != NULL && strstr(conditionName, invariant_substr) != NULL)))
	{
		strlcpy(pgshim_errmsg, conditionName != NULL ? conditionName : "Assert", sizeof(pgshim_errmsg));
		snprintf(pgshim_errloc, sizeof(pgshim_errloc), "%s:%d Assert", fileName, lineNumber);
		armed = false;
		_longjmp(try_jmp, 1);
	}
	fprintf(stderr, "TRAP: failed Assert(\"%s\"), File: \"%s\", Line: %d\n", conditionName, fileName, lineNumber);
	abort();
}
#else
bool
pgshim_try_invariant(void (*fn) (void *), void *arg, const char *assert_substr)
{
	return pgshim_try(fn, arg);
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

__attribute__((weak)) Size
get_hash_memory_limit(void)
{
	return (Size) 64 * 1024 * 1024;
}

__attribute__((weak)) void
LWLockInitialize(LWLock *lock, int tranche_id)
{
	(void) lock;
	(void) tranche_id;
}

__attribute__((weak)) bool
LWLockAcquire(LWLock *lock, LWLockMode mode)
{
	(void) lock;
	(void) mode;
	return true;
}

__attribute__((weak)) bool
LWLockConditionalAcquire(LWLock *lock, LWLockMode mode)
{
	(void) lock;
	(void) mode;
	return true;
}

__attribute__((weak)) void
LWLockRelease(LWLock *lock)
{
	(void) lock;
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

/* Stand-in for PG RecoveryInProgress: standalone harnesses are never in server recovery. */
__attribute__((weak)) bool
RecoveryInProgress(void)
{
	return false;
}

/* Stand-in for PG ShmemInitStruct: no server shared memory in standalone harnesses. */
__attribute__((weak)) void *
ShmemInitStruct(const char *name, Size size, bool *foundPtr)
{
	static uint32_t dsm_dir_made = 1;

	(void) size;
	if (name != NULL && strcmp(name, "pg_sift_dsm_dir_made") == 0)
	{
		if (foundPtr != NULL)
			*foundPtr = true;
		return &dsm_dir_made;
	}
	if (foundPtr != NULL)
		*foundPtr = false;
	return NULL;
}

static LWLockPadded pgshim_lwlocks[NUM_INDIVIDUAL_LWLOCKS];
__attribute__((weak)) LWLockPadded *MainLWLockArray = pgshim_lwlocks;
__attribute__((weak)) ResourceOwner CurrentResourceOwner = NULL;

__attribute__((weak)) ResourceOwner ResourceOwnerCreate(ResourceOwner parent, const char *name) { return (ResourceOwner) (uintptr_t) 1; }
__attribute__((weak)) void ResourceOwnerRelease(ResourceOwner owner, ResourceReleasePhase phase, bool isCommit, bool isTopLevel) {}
__attribute__((weak)) void ResourceOwnerDelete(ResourceOwner owner) {}

/*
 * The shared memory of the server: mapped before main, so that every process a test forks sees the same segments at the same addresses, and one outlives the process that made it. A segment
 * is never unmapped or reused: the pages of the region that nothing touches cost nothing.
 */
#define PGSHIM_SHMEM_BYTES	((size_t) 4 << 30)
#define PGSHIM_SHMEM_PAGE	4096

typedef struct PgShimNamedDsm
{
	char name[64];
	void *addr;
} PgShimNamedDsm;

typedef struct PgShimDsmSeg
{
	dsm_handle handle;
	_Atomic(void *) addr;
} PgShimDsmSeg;

typedef struct PgShimShmem
{
	atomic_size_t used;
	atomic_uint nsegs;
	atomic_flag named_lock;
	PgShimNamedDsm named[64];
	PgShimDsmSeg segs[1024];
} PgShimShmem;

static PgShimShmem *pgshim_shmem;

__attribute__((constructor)) static void
pgshim_shmem_map(void)
{
	void	   *p = mmap(NULL, PGSHIM_SHMEM_BYTES, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);

	if (p == MAP_FAILED)
	{
		perror("pgshim: shared memory");
		abort();
	}
	pgshim_shmem = p;
	atomic_store(&pgshim_shmem->used, TYPEALIGN(PGSHIM_SHMEM_PAGE, sizeof(PgShimShmem)));
}

static void *
pgshim_shmem_alloc(size_t size)
{
	size_t		at = atomic_load(&pgshim_shmem->used);

	do
	{
		if (size > PGSHIM_SHMEM_BYTES - PGSHIM_SHMEM_PAGE - at)
			return NULL;
	} while (!atomic_compare_exchange_weak(&pgshim_shmem->used, &at, at + TYPEALIGN(PGSHIM_SHMEM_PAGE, size)));
	return (char *) pgshim_shmem + at;
}

/* The named segment, made on the first call; its lock is held on return, so that no other process sees it before its init */
static void *
pgshim_named_dsm_get(const char *name, size_t size, bool *found)
{
	PgShimNamedDsm *free_slot = NULL;

	while (atomic_flag_test_and_set(&pgshim_shmem->named_lock))
		sched_yield();
	*found = false;
	if (name == NULL || size == 0)
		return NULL;
	for (int i = 0; i < (int) lengthof(pgshim_shmem->named); i++)
	{
		PgShimNamedDsm *n = &pgshim_shmem->named[i];

		if (n->addr == NULL)
		{
			free_slot = n;
			break;
		}
		if (strcmp(n->name, name) == 0)
		{
			*found = true;
			return n->addr;
		}
	}
	if (free_slot == NULL || (free_slot->addr = pgshim_shmem_alloc(size)) == NULL)
		return NULL;
	strlcpy(free_slot->name, name, sizeof(free_slot->name));
	return free_slot->addr;
}

__attribute__((weak)) void *
#if PG_VERSION_NUM >= 190000
GetNamedDSMSegment(const char *name, size_t size, void (*init_callback) (void *, void *), bool *found, void *arg)
#else
GetNamedDSMSegment(const char *name, size_t size, void (*init_callback) (void *), bool *found)
#endif
{
	bool		existed = false;
	void	   *p = pgshim_named_dsm_get(name, size, &existed);

	if (p != NULL && !existed && init_callback != NULL)
#if PG_VERSION_NUM >= 190000
		init_callback(p, arg);
#else
		init_callback(p);
#endif
	atomic_flag_clear(&pgshim_shmem->named_lock);
	if (found != NULL)
		*found = existed;
	return p;
}

__attribute__((weak)) dsm_segment *
dsm_create(Size size, int flags)
{
	void	   *p = pgshim_shmem_alloc(Max(size, 1));
	unsigned	i = p != NULL ? atomic_fetch_add(&pgshim_shmem->nsegs, 1) : 0;

	if (p == NULL || i >= lengthof(pgshim_shmem->segs))
		return NULL;
	pgshim_shmem->segs[i].handle = (dsm_handle) (i + 1);
	atomic_store(&pgshim_shmem->segs[i].addr, p);
	return (dsm_segment *) &pgshim_shmem->segs[i];
}

__attribute__((weak)) dsm_segment *
dsm_find_mapping(dsm_handle h)
{
	return h >= 1 && h <= lengthof(pgshim_shmem->segs) && atomic_load(&pgshim_shmem->segs[h - 1].addr) != NULL ? (dsm_segment *) &pgshim_shmem->segs[h - 1] : NULL;
}
__attribute__((weak)) dsm_segment *dsm_attach(dsm_handle h) { return dsm_find_mapping(h); }
__attribute__((weak)) void *dsm_segment_address(dsm_segment *seg) { return seg != NULL ? atomic_load(&((PgShimDsmSeg *) seg)->addr) : NULL; }
__attribute__((weak)) dsm_handle dsm_segment_handle(dsm_segment *seg) { return seg != NULL ? ((PgShimDsmSeg *) seg)->handle : DSM_HANDLE_INVALID; }
__attribute__((weak)) void dsm_detach(dsm_segment *seg) {}
__attribute__((weak)) void dsm_pin_mapping(dsm_segment *seg) {}
__attribute__((weak)) void dsm_pin_segment(dsm_segment *seg) {}
__attribute__((weak)) void dsm_unpin_segment(dsm_handle h) {}
__attribute__((weak)) void on_dsm_detach(dsm_segment *seg, on_dsm_detach_callback function, Datum arg) {}
__attribute__((weak)) BlockNumber RelationGetNumberOfBlocksInFork(Relation relation, ForkNumber forkNum) { return 0; }
__attribute__((weak)) uint32 GetSysCacheHashValue(int cacheId, Datum key1, Datum key2, Datum key3, Datum key4) { return (uint32) key1; }
__attribute__((weak)) int pg_database_encoding_max_length(void) { return 4; }
__attribute__((weak)) void check_stack_depth(void) {}
__attribute__((weak)) bool stack_is_too_deep(void) { return false; }

/* Stand-in for libpgport's pg_strong_random so standalone harnesses never pull in OpenSSL (-lcrypto). */
__attribute__((weak)) bool
pg_strong_random(void *buf, size_t len)
{
	static uint64 state = UINT64CONST(0x9e3779b97f4a7c15);
	uint8	   *p = (uint8 *) buf;

	while (len > 0)
	{
		uint64		z = __atomic_fetch_add(&state, UINT64CONST(0x9e3779b97f4a7c15), __ATOMIC_RELAXED);
		size_t		n = len < sizeof(z) ? len : sizeof(z);

		z = (z ^ (z >> 30)) * UINT64CONST(0xbf58476d1ce4e5b9);
		z = (z ^ (z >> 27)) * UINT64CONST(0x94d049bb133111eb);
		z ^= z >> 31;
		memcpy(p, &z, n);
		p += n;
		len -= n;
	}
	return true;
}
