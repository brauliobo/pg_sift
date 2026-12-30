/*
 * test/bench_on/host.c - the calls of the server the standalone harnesses make (allocation, sort, ereport), linked into each by test/bench_on/run.sh: an error raised fails the run.
 */
#include "postgres.h"
#include "core/cachebudget.h"

#include <stdio.h>
#include <stdlib.h>
#include <time.h>

#include "host.h"

#undef fprintf
#undef qsort

MemoryContext CurrentMemoryContext = NULL;

void sift_mem_release_os(Size freed_bytes) {}

void *
palloc(Size size)
{
	return malloc(size);
}

void *
MemoryContextAlloc(MemoryContext context, Size size)
{
	return malloc(size);
}

void *
MemoryContextAllocZero(MemoryContext context, Size size)
{
	return calloc(1, size);
}

void *
MemoryContextAllocHuge(MemoryContext context, Size size)
{
	return malloc(size);
}

Size
mul_size(Size a, Size b)
{
	if (b != 0 && a > SIZE_MAX / b)
	{
		fprintf(stderr, "FAIL: allocation size overflow\n");
		exit(1);
	}
	return a * b;
}

void *
repalloc(void *p, Size size)
{
	return realloc(p, size);
}

void
pfree(void *p)
{
	free(p);
}

void
pg_qsort(void *base, size_t n, size_t size, int (*cmp) (const void *, const void *))
{
	qsort(base, n, size, cmp);
}

bool
errstart_cold(int elevel, const char *domain)
{
	fprintf(stderr, "FAIL: an error was raised\n");
	exit(1);
}

int
errmsg_internal(const char *fmt,...)
{
	return 0;
}

void
errfinish(const char *filename, int lineno, const char *funcname)
{
	exit(1);
}

double
bench_cpu_ns(void)
{
	struct timespec t;

	clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &t);
	return t.tv_sec * 1e9 + t.tv_nsec;
}
