#include "postgres.h"
#include "core/bounds.h"

#include "miscadmin.h"
#include "storage/buffile.h"

#include "col/f2/scope/spool.h"

#define FAN_IN 8

typedef SiftScopeMemberKey Row;

typedef struct Run
{
	uint64		at;
	uint64		end;
	uint32		pos;
	Row		   *page;
} Run;

struct SiftScopeSpool
{
	SiftMemTracker *mem;
	SiftScopeSpool *keys;
	BufFile    *file;
	uint64		total;
	uint64		at;
	uint32		n;
	uint32		page_rows;
	uint32		run_rows;
#ifdef SIFT_TESTING
	uint64		comparisons;
	uint64		reads;
	uint64		writes;
	uint32		passes;
#endif
	Size		run_limit;
	Row		   *rows;
};

static int
row_order(const void *a, const void *b, void *arg)
{
	const Row  *x = a,
			   *y = b;

#ifdef SIFT_TESTING
	((SiftScopeSpool *) arg)->comparisons++;
#endif
	if (x->member != y->member)
		return x->member < y->member ? -1 : 1;
	return x->key < y->key ? -1 : x->key > y->key;
}

SiftScopeSpool *
sift_scope_spool_new(SiftMemTracker *mem, SiftScopeRun kind)
{
	SiftScopeSpool *s = sift_mem_alloc(mem, mem->root_cx, sizeof(*s));
	const bool	read = kind == SIFT_RUN_READ || kind == SIFT_RUN_READ_INDEXED;
	const bool	indexed = kind == SIFT_RUN_INDEXED || kind == SIFT_RUN_READ_INDEXED;
	uint32		rows = kind == SIFT_RUN_INDEXED ? SIFT_PAIR_RUN_ROWS :
		read ? SIFT_PAIR_RUN_ROWS / 8 : SIFT_PAIR_RUN_ROWS / 2;
	Size		bytes = mul_size(rows, sizeof(Row));

	if (sift_mem_would_exceed(mem, bytes))
	{
		rows = Max(1U, (uint32) (SIFT_MEM_EXACT_BLOCK / sizeof(Row)));
		bytes = mul_size(rows, sizeof(Row));
	}
	*s = (SiftScopeSpool) {.mem = mem,.run_rows = rows};
	s->run_limit = read ? Min(mem->budget / 4, MaxAllocSize) : bytes;
	s->rows = sift_mem_alloc(mem, mem->root_cx, bytes);
	if (indexed)
	{
		s->keys = sift_mem_alloc(mem, mem->root_cx, sizeof(*s));
		*s->keys = (SiftScopeSpool) {.mem = mem};
	}
	(void) sift_mem_used(mem);
	return s;
}

bool
sift_scope_spool_spilled(const SiftScopeSpool *s)
{
	return s->file != NULL;
}

SiftScopeMemberKey *
sift_scope_spool_rows(SiftScopeSpool *s, uint32 *n)
{
	Assert(s->file == NULL);
	*n = s->n;
	return s->rows;
}

static BufFile *
new_file(SiftScopeSpool *s)
{
	MemoryContext old = MemoryContextSwitchTo(s->mem->root_cx);
	BufFile    *f = BufFileCreateTemp(false);

	MemoryContextSwitchTo(old);
	(void) sift_mem_used(s->mem);
	return f;
}

static void
write_run(SiftScopeSpool *s, Row *rows, uint32 n)
{
	sift_phase_visit(sift_resource_id(scope_members_sort, write_run_visits, count));
	if (s->file == NULL)
		s->file = new_file(s);
	qsort_arg(rows, n, sizeof(Row), row_order, s);
	BufFileWrite(s->file, rows, n * sizeof(Row));
#ifdef SIFT_TESTING
	s->writes += n;
#endif
}

static void
spill(SiftScopeSpool *s)
{
	sift_phase_visit(sift_resource_id(scope_pair_probe, spill_visits, count));
	write_run(s, s->rows, s->n);
	if (s->keys != NULL)
	{
		for (uint32 i = 0; i < s->n; i++)
			s->rows[i] = (Row) {s->rows[i].key, 0};
		write_run(s->keys, s->rows, s->n);
		s->keys->total += s->n;
	}
	s->n = 0;
}

void
sift_scope_spool_put(SiftScopeSpool *s, int64 a, int64 b)
{
	sift_phase_visit(sift_resource_id(scope_members_sort, scope_spool_put_visits, count));
	if (s->n == s->run_rows)
	{
		const Size bytes = mul_size(s->run_rows, 2 * sizeof(Row));

		if (s->file == NULL && bytes <= s->run_limit && !sift_mem_would_exceed(s->mem, bytes))
		{
			s->rows = repalloc(s->rows, bytes);
			s->run_rows *= 2;
			(void) sift_mem_used(s->mem);
		}
		else
			spill(s);
	}
	s->rows[s->n++] = (Row) {a, b};
	s->total++;
}

static void
load_page(SiftScopeSpool *s, Run *r)
{
	const uint32 count = Min(s->page_rows, r->end - r->at);

	sift_phase_visit(sift_resource_id(scope_pair_probe, load_page_visits, count));
	CHECK_FOR_INTERRUPTS();
	if (BufFileSeek(s->file, 0, r->at * sizeof(Row), SEEK_SET) != 0)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek to scope pair run: %m")));
	BufFileReadExact(s->file, r->page, count * sizeof(Row));
	r->pos = 0;
#ifdef SIFT_TESTING
	s->reads += count;
#endif
}

static void
merge_runs(SiftScopeSpool *s, Run *run, BufFile *out, uint64 start, uint64 width)
{
	uint32		n = 0;

	sift_phase_visit(sift_resource_id(scope_pair_probe, merge_runs_visits, count));
	for (uint64 i = start; i < s->total && n < FAN_IN; i += width)
	{
		run[n].at = i;
		run[n].end = Min(i + width, s->total);
		load_page(s, &run[n++]);
	}
	for (;;)
	{
		Row		   *best = NULL;
		Run		   *winner = NULL;

		for (uint32 i = 0; i < n; i++)
		{
			Run		   *r = &run[i];
			Row		   *row = &r->page[r->pos];

			if (r->at < r->end && (best == NULL || row_order(row, best, s) < 0))
			{
				best = row;
				winner = r;
			}
		}
		if (best == NULL)
			break;
		BufFileWrite(out, best, sizeof(*best));
#ifdef SIFT_TESTING
		s->writes++;
#endif
		if (++winner->at < winner->end && ++winner->pos == s->page_rows)
			load_page(s, winner);
	}
}

static void
merge_passes(SiftScopeSpool *s, uint32 run_rows, Row *reuse, uint32 reuse_rows)
{
	sift_phase_visit(sift_resource_id(scope_members_sort, merge_passes_visits, count));
	Row		   *pages = reuse;
	Run			run[FAN_IN];

	if (pages == NULL)
	{
		Size		bytes = (Size) sift_mem_sort_kb(128) * 1024 / 2;

		if (sift_mem_would_exceed(s->mem, bytes))
			bytes = (Size) FAN_IN * 32 * sizeof(Row);
		pages = sift_mem_alloc(s->mem, s->mem->root_cx, bytes);
		s->page_rows = bytes / FAN_IN / sizeof(Row);
	}
	else
		s->page_rows = reuse_rows / FAN_IN;

	for (int i = 0; i < FAN_IN; i++)
		run[i].page = pages + i * s->page_rows;
	for (uint64 width = run_rows; width < s->total; width *= FAN_IN)
	{
		BufFile    *out = new_file(s);

		for (uint64 i = 0; i < s->total; i += FAN_IN * width)
			merge_runs(s, run, out, i, width);
		BufFileClose(s->file);
		s->file = out;
#ifdef SIFT_TESTING
		s->passes++;
#endif
	}
	if (reuse == NULL)
		pfree(pages);
	sift_scope_spool_seek(s, 0);
}

SiftScopeSpool *
sift_scope_spool_sort(SiftScopeSpool *s)
{
	Size		merge_bytes;
	Row		   *reuse = NULL;
	uint32		reuse_rows = 0;

	sift_phase_visit(sift_resource_id(scope_pair_probe, scope_spool_sort_visits, count));
	if (s->file == NULL)
	{
		qsort_arg(s->rows, s->n, sizeof(Row), row_order, s);
		s->at = 0;
		return NULL;
	}
	spill(s);
	merge_bytes = (Size) sift_mem_sort_kb(128) * 1024 / 2;
	if (sift_mem_would_exceed(s->mem, merge_bytes) && s->run_rows >= FAN_IN)
	{
		reuse = s->rows;
		reuse_rows = s->run_rows;
	}
	else
	{
		pfree(s->rows);
		s->rows = NULL;
	}
	merge_passes(s, s->run_rows, reuse, reuse_rows);
	if (s->keys != NULL)
		merge_passes(s->keys, s->run_rows, reuse, reuse_rows);
	if (s->rows != NULL)
	{
		pfree(s->rows);
		s->rows = NULL;
	}
	return s->keys;
}

void
sift_scope_spool_seek(SiftScopeSpool *s, uint64 row)
{
	if (s->file != NULL && BufFileSeek(s->file, 0, row * sizeof(Row), SEEK_SET) != 0)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek in scope pair run: %m")));
	s->at = row;
}

bool
sift_scope_spool_next(SiftScopeSpool *s, int64 *a, int64 *b)
{
	Row			row;

	sift_phase_visit(sift_resource_id(scope_pair_probe, scope_spool_next_visits, count));
	if (s->at == s->total)
		return false;
	if (s->file == NULL)
		row = s->rows[s->at];
	else
	{
		BufFileReadExact(s->file, &row, sizeof(row));
#ifdef SIFT_TESTING
		s->reads++;
#endif
	}
	s->at++;
	*a = row.member;
	*b = row.key;
	return true;
}

void
sift_scope_spool_free(SiftScopeSpool *s)
{
#ifdef SIFT_TESTING
	elog(DEBUG1, "scope pair sort: rows=" UINT64_FORMAT " passes=%u read=" UINT64_FORMAT
		 " written=" UINT64_FORMAT " comparisons=" UINT64_FORMAT " stream=%s",
		 s->total, s->passes, s->reads, s->writes, s->comparisons, s->keys ? "members" : "keys");
#endif
	if (s->keys != NULL)
		sift_scope_spool_free(s->keys);
	if (s->file != NULL)
		BufFileClose(s->file);
	if (s->rows != NULL)
		pfree(s->rows);
	pfree(s);
}
