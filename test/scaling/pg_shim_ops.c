/*
 * test/scaling/pg_shim_ops.c - the backend symbols the sources under test reach (allocation, sort, errors), counted by op_counters.h. Every palloc is its own
 * malloc, so that AddressSanitizer sees an overrun; an ereport aborts: a case that reaches one is wrong.
 */
#include "postgres.h"

#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>

#include "core/cpu.h"
#include "core/sift.h"
#include "op_counters.h"

SiftCpu sift_cpu = {0};

void
sift_cpu_register(SiftDispatchRebind fn)
{
	if (fn)
		fn(&sift_cpu);
}

int sift_format_version = SIFT_F2_FMT_2_4;
int sift_format_write_ceiling = SIFT_F2_FMT_2_4;
int sift_format_24_compat = SIFT_F24_COMPAT_LATEST;

MemoryContext CurrentMemoryContext = (MemoryContext) 1;

typedef struct Chunk
{
	struct Chunk *prev;
	struct Chunk *next;
	_Alignas(max_align_t) size_t size;
} Chunk;

static Chunk *chunk_live;

static void
chunk_link(Chunk *c)
{
	c->prev = NULL;
	c->next = chunk_live;
	if (chunk_live != NULL)
		chunk_live->prev = c;
	chunk_live = c;
}

static void
chunk_unlink(Chunk *c)
{
	if (c->prev != NULL)
		c->prev->next = c->next;
	else
		chunk_live = c->next;
	if (c->next != NULL)
		c->next->prev = c->prev;
}

void
pg_shim_ops_reset(void)
{
	while (chunk_live != NULL)
	{
		Chunk	   *next = chunk_live->next;

		free(chunk_live);
		chunk_live = next;
	}
}

static void *
chunk_alloc(size_t size, bool zero)
{
	Chunk	   *c = malloc(sizeof(Chunk) + size);

	if (c == NULL)
		abort();
	c->size = size;
	chunk_link(c);
	OP_ADD(OP_ALLOCS, 1);
	OP_ADD(OP_ALLOC_BYTES, size);
	if (zero)
		memset(c + 1, 0, size);
	return c + 1;
}

void *
palloc(Size size)
{
	return chunk_alloc(size, false);
}

void *
palloc_mul(Size a, Size b)
{
	Size		size;

	if (__builtin_mul_overflow(a, b, &size))
		abort();
	return palloc(size);
}

void *
palloc_aligned(Size size, Size alignto, int flags)
{
	if (alignto > _Alignof(Chunk))
		abort();
	return chunk_alloc(size, flags & MCXT_ALLOC_ZERO);
}

void *
palloc0(Size size)
{
	return chunk_alloc(size, true);
}

void *
MemoryContextAlloc(MemoryContext cxt, Size size)
{
	return chunk_alloc(size, false);
}

void *
MemoryContextAllocZero(MemoryContext cxt, Size size)
{
	return chunk_alloc(size, true);
}

void *
MemoryContextAllocExtended(MemoryContext cxt, Size size, int flags)
{
	return chunk_alloc(size, (flags & MCXT_ALLOC_ZERO) != 0);
}

void *
MemoryContextAllocAligned(MemoryContext cxt, Size size, Size alignto, int flags)
{
	return chunk_alloc(size, (flags & MCXT_ALLOC_ZERO) != 0);
}

void *
MemoryContextAllocHuge(MemoryContext cxt, Size size)
{
	return chunk_alloc(size, false);
}

void *
repalloc_huge(void *p, Size size)
{
	return repalloc(p, size);
}

void *
repalloc0(void *p, Size oldsize, Size size)
{
	char	   *q = repalloc(p, size);

	if (size > oldsize)
		memset(q + oldsize, 0, size - oldsize);
	return q;
}

void *
repalloc_mul(void *p, Size a, Size b)
{
	Size		size;

	if (__builtin_mul_overflow(a, b, &size))
		abort();
	return repalloc(p, size);
}

void
MemoryContextRegisterResetCallback(MemoryContext cxt, MemoryContextCallback *cb)
{
	(void) cxt;
	(void) cb;
}

void *
repalloc(void *p, Size size)
{
	Chunk	   *old = (Chunk *) p - 1;
	Chunk	   *prev = old->prev;
	Chunk	   *next = old->next;
	Chunk	   *c = realloc(old, sizeof(Chunk) + size);

	if (c == NULL)
		abort();
	c->size = size;
	c->prev = prev;
	c->next = next;
	if (prev != NULL)
		prev->next = c;
	else
		chunk_live = c;
	if (next != NULL)
		next->prev = c;
	OP_ADD(OP_ALLOCS, 1);
	OP_ADD(OP_ALLOC_BYTES, size);
	return c + 1;
}

void
pfree(void *p)
{
	Chunk	   *c;

	if (p == NULL)
		return;
	c = (Chunk *) p - 1;
	chunk_unlink(c);
	free(c);
}

typedef struct SortJob
{
	int			(*cmp) (const void *, const void *, void *);
	int			(*plain) (const void *, const void *);
	void	   *arg;
} SortJob;

static int
counted_cmp(const void *a, const void *b, void *job)
{
	const SortJob *j = job;

	OP_ADD(OP_SORT_CALLS, 1);
	return j->plain ? j->plain(a, b) : j->cmp(a, b, j->arg);
}

void
pg_qsort(void *base, size_t n, size_t size, int (*cmp) (const void *, const void *))
{
	SortJob		j = {.plain = cmp};

	qsort_r(base, n, size, counted_cmp, &j);
}

void
qsort_arg(void *base, size_t n, size_t size, int (*cmp) (const void *, const void *, void *), void *arg)
{
	SortJob		j = {.cmp = cmp, .arg = arg};

	qsort_r(base, n, size, counted_cmp, &j);
}

bool
errstart_cold(int elevel, const char *domain)
{
	return true;
}

int
errcode(int sqlerrcode)
{
	return 0;
}

int
errmsg(const char *fmt,...)
{
	fprintf(stderr, "scaling harness: unexpected ereport: %s\n", fmt);
	return 0;
}

int
errmsg_internal(const char *fmt,...)
{
	fprintf(stderr, "scaling harness: unexpected ereport: %s\n", fmt);
	return 0;
}

int
errhint(const char *fmt,...)
{
	return 0;
}

int
errdetail(const char *fmt,...)
{
	return 0;
}

void
errfinish(const char *filename, int lineno, const char *funcname)
{
	fprintf(stderr, "scaling harness: ereport at %s:%d in %s\n", filename, lineno, funcname);
	abort();
}

int temp_file_limit = -1;
int pgshim_sqlstate;
char pgshim_errmsg[512];
char pgshim_errhint[256];
void (*pgshim_error_hook) (void);

void *
palloc0_mul(Size size, Size count)
{
	return palloc0(size * count);
}
