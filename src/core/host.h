/*
 * core/host.h - the host interface of the portable core.
 *
 * The files listed in portable.list (the codec, dictionary, segment reader/writer, evaluator, scoring kernels, analyzer
 * and query language) are compiled by every host: the PostgreSQL extension, the SQLite extension and whatever comes next.
 * They include this header and nothing else of the host: scripts/check/portable.sh enforces it in CI.
 *
 * The contract is the vocabulary below, which every host provides with the semantics of PostgreSQL's:
 *
 *   memory       palloc/palloc0/repalloc/pfree/pstrdup, MemoryContext (AllocSet*, MemoryContextReset/Delete/SwitchTo),
 *                everything allocated in a context goes away with it
 *   errors       ereport(ERROR, ...)/elog never return; the host unwinds to its caller (longjmp, exception, ...)
 *   hashing      hash_bytes_extended, hash_bytes_uint32_extended (PostgreSQL's own functions: a stored sketch of col/hll.c must hash as the SQL aggregate does; the embedded hosts write no sketch and refuse)
 *   strings      StringInfo, List (pointers), HTAB (fixed-size keys), text/varlena (len + bytes), UTF-8 helpers (pg_mb*)
 *   regex        pg_regcomp/pg_regexec/pg_regfree over pg_wchar
 *   bits, atomics, spin locks, condition variables, dsa_*: the primitives of bm25/parallel.c, which a host without shared memory implements
 *                with threads and malloc
 *   temp files   BufFile (the sorted runs of bm25/runs/runs.c), SharedFileSet (only the PostgreSQL parallel build asks for one), binaryheap
 *   storage      the page/extent store of core/f1/store/store.h: Relation, Buffer, ReadBuffer/ReleaseBuffer, GenericXLog and the
 *                stream reader/writer. This is a link-time interface (core/f1/store/store.c in PostgreSQL, sqlite/store.c in
 *                SQLite): the hot path (sift_sr_get) is a plain call, never a table of function pointers.
 *   options      sift_host_enum_option: a process setting with a fixed set of values (sift.simd)
 *
 * PostgreSQL: the real headers, so the macros are PostgreSQL's own and the core compiles to exactly the calls it made
 * before this header existed. SQLite: sqlite/host/host.h implements the vocabulary over malloc, setjmp and SQLite rows.
 * MariaDB: mariadb/host/host.h, the same C library vocabulary (it includes sqlite/host/host.h) over mapped segment files.
 * To add a host, provide a header with this vocabulary, define SIFT_HOST_<NAME> and add the branch below
 * walks through what the SQLite one does. New code in a portable file uses this vocabulary only (CONTRIBUTING.md).
 */
#ifndef SIFT_HOST_H
#define SIFT_HOST_H

/* A function the files of one module share (a *_int.h header) and that is no symbol of the extension: hidden, as a static one is. */
#define SIFT_INTERNAL __attribute__((visibility("hidden")))

#if defined(SIFT_HOST_SQLITE) || defined(SIFT_HOST_MARIADB)

#include <host.h>				/* the host's own, on -I: a quoted name would find this file first */

#else							/* PostgreSQL */

#include "postgres.h"

#include "access/genam.h"
#include "access/generic_xlog.h"
#include "access/parallel.h"
#include "catalog/pg_collation_d.h"
#include "common/hashfn.h"
#include "common/int.h"
#include "common/shortest_dec.h"
#include "lib/binaryheap.h"
#include "miscadmin.h"
#include "port/atomics.h"
#include "port/pg_bitutils.h"
#include "regex/regex.h"
#include "storage/buffile.h"
#include "storage/condition_variable.h"
#include "storage/s_lock.h"
#include "storage/sharedfileset.h"
#include "utils/builtins.h"
#include "utils/guc.h"
#include "utils/wait_event.h"
#include "utils/memutils.h"

/* the PostgreSQL 17..19 differences (and the planner and executor headers only the PostgreSQL host needs) */
#include "core/compat.h"
#include "core/errctx.h"

typedef struct config_enum_entry SiftEnumEntry;

/* The lock of the process-wide caches of the engine (bm25/prefix.c): a PostgreSQL backend is alone in its process */
#define sift_host_cache_lock()		((void) 0)
#define sift_host_cache_unlock()	((void) 0)

#define sift_host_enum_option(name, short_desc, long_desc, var, boot, options, assign) \
	DefineCustomEnumVariable(name, short_desc, long_desc, var, boot, options, PGC_USERSET, 0, NULL, assign, NULL)

#endif

/*
 * A condition the code rules out (a cap the caller checked, a table the planner built, a state the previous step left):
 * Assert in an assert build, an ERROR with SQLSTATE XX000 otherwise, so a test that reaches it still fails loud. It is the
 * only XX000 of the extension (scripts/check/errors.sh). A condition a user can reach is an ereport with its own errcode,
 * 54000 for a limit, 0A000 for an unsupported case, XX001/XX002 for damaged data, and says what to do about it.
 */
#ifdef USE_ASSERT_CHECKING
#define SIFT_INVARIANT(cond, ...) \
	do { \
		if (unlikely(!(cond))) \
		{ \
			elog(WARNING, __VA_ARGS__); \
			Assert(false); \
		} \
	} while (0)
#else
#define SIFT_INVARIANT(cond, ...) \
	do { \
		if (unlikely(!(cond))) \
			elog(ERROR, __VA_ARGS__);	/* check-errors: allow */ \
	} while (0)
#endif

/*
 * An argument of a function that is not STRICT and cannot be NULL: the error names the function and the argument (SQLSTATE 22004), where reading
 * it would take the value of no datum.
 */
#define SIFT_ARG_REQUIRED(n, fn, arg) \
	do { \
		if (PG_ARGISNULL(n)) \
			ereport(ERROR, (errcode(ERRCODE_NULL_VALUE_NOT_ALLOWED), errmsg("%s: the argument %s must not be NULL", fn, arg))); \
	} while (0)

/*
 * The grow of an array that is allocated on its first use: p = p ? repalloc(p, n) : palloc(n), with n written once.
 * _IN allocates in the given context, _HUGE_IN is the allocation above 1 GB. Macros: a hot append keeps its compare and branch.
 */
#define SIFT_REGROW(p, n)				((p) = (p) ? repalloc((p), (n)) : palloc(n))
#define SIFT_REGROW_IN(cx, p, n)		((p) = (p) ? repalloc((p), (n)) : MemoryContextAlloc((cx), (n)))
#define SIFT_REGROW_HUGE_IN(cx, p, n)	((p) = (p) ? repalloc_huge((p), (n)) : MemoryContextAllocHuge((cx), (n)))

/*
 * The arrays a segment writer builds are freed with the segment, and the host should give that memory back to the system when they are: the writer asks (once for each
 * segment) before its first one. PostgreSQL on glibc: handler.c. The other hosts do nothing.
 */
extern void sift_host_pin_heap(void);

/* The context of the workspaces a codec keeps between its calls on the backend thread (col/compress.c), freed by their owner. PostgreSQL: a cache context (core/handler.c). The other hosts: their top one. */
extern MemoryContext sift_host_codec_context(void);

#endif							/* SIFT_HOST_H */
