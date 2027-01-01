/*
 * pgshim.h - the backend of the standalone harnesses (test/unit, test/fuzz, tools/colcodec, tools/analyze, tools/query): the allocation, string
 * and error symbols of the sources under test, so that they link and run without a server, under AddressSanitizer and UBSan.
 *
 * Every palloc is its own malloc, so that AddressSanitizer sees any overrun, with the limits of the real allocator (more than 1 GB
 * needs the huge variants) and all chunks linked: pgshim_reset frees what a statement left behind (a backend frees it with its memory
 * context), and does it at exit, ahead of LeakSanitizer, so that what it reports is a real malloc leak.
 */
#ifndef PGSHIM_H
#define PGSHIM_H

#include <stdbool.h>
#include <stddef.h>

/* The SQLSTATE (0: an elog(ERROR) has none), message and source line of the last error */
extern int	pgshim_sqlstate;
extern char pgshim_errmsg[512];
extern char pgshim_errhint[512];
extern char pgshim_errloc[128];
/* What GetDatabaseEncoding() answers (PG_UTF8) */
extern int	pgshim_encoding;

/* Runs fn(arg) the way a backend runs a statement: an ereport(ERROR) unwinds to here and the call returns false. Outside it, an error aborts */
extern bool pgshim_try(void (*fn) (void *), void *arg);
/* Like pgshim_try(), and under --enable-cassert also catches an Assert(cond) matching assert_substr (SIFT_INVARIANT) without masking other assertions */
extern bool pgshim_try_invariant(void (*fn) (void *), void *arg, const char *assert_substr);
/* Set by a test whose code under test catches errors (PG_TRY): an ereport(ERROR) calls it (it does not return) to unwind there, as a backend does, in place of the jump to pgshim_try */
extern void (*pgshim_error_hook) (void);
/* Everything palloc'd so far (the set-up of a target) stays; pgshim_reset frees what comes after */
extern void pgshim_keep(void);
extern void pgshim_reset(void);
/* The bytes palloc'd and not freed (the chunks pgshim_keep made permanent excluded) */
extern size_t pgshim_live_bytes(void);
/* Peak bytes allocated above the live total at the last peak reset. */
extern void pgshim_reset_peak_bytes(void);
extern size_t pgshim_peak_bytes(void);
/* The harness links no storage layer: aborts with the symbol that was reached */
extern void pgshim_unreached(const char *what) __attribute__((noreturn));

/* Opens and closes a transaction with a real ResourceOwner so spill files and other owned resources work as in a backend */
extern void pgshim_xact_begin(void);
extern void pgshim_xact_end(void);

/* BufFile I/O counters for unit tests measuring temporary-file spill behavior */
extern void pgshim_buffile_reset_stats(void);
extern size_t pgshim_buffile_creates(void);
extern size_t pgshim_buffile_bytes_written(void);
extern size_t pgshim_buffile_live(void);
extern size_t pgshim_buffile_peak_bytes_live(void);
/* BufFileClose raises, as when the disk is full and the last bytes cannot be written out */
extern bool pgshim_buffile_close_raises;

#endif
