/*
 * col/f2/cube/build_member.c - membership run buffer, external merge sort, and run-uid assignment
 * for a summary build (build_int.h).
 */
/* check-memory: allow-allocs the membership runs and sort buffers of one build, which the budget bounds */
#include "core/host.h"
#include "storage/fd.h"

#include "core/granule_rows.h"
#include "col/f2/cube/build_int.h"

/* Sort by key, excluded runs first, then run ordinal. */
#define MEMBER_PAGE (BLCKSZ / sizeof(uint64))
#define MEMBER_RUN SIFT_GRANULE_ROWS
#define MEMBER_INCLUDED (UINT32_C(1) << 31)

StaticAssertDecl(SIFT_GRANULE_ROWS <= (1U << 15), "granule rows fit in 16-bit run bounds");

static inline uint64
membership_key(const SiftMembership *item)
{
	const uint32 ord = ((uint32) item->hi << 16) | item->lo;
	const uint32 inc = (item->run & (1U << 15)) ? MEMBER_INCLUDED : 0;
	const uint32 run_idx = item->run & ((1U << 15) - 1);

	return ((uint64) ord << 32) | (uint64) (inc | run_idx);
}

static int
member_cmp(const void *a, const void *b)
{
	const uint64 x = membership_key(a);
	const uint64 y = membership_key(b);

	return (x > y) - (x < y);
}

typedef struct MemberCursor
{
	uint64		pos;
	uint64		end;
	uint64	   *page;
} MemberCursor;

static BufFile *
member_file(MemoryContext cx)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	BufFile    *file = BufFileCreateTemp(false);

	MemoryContextSwitchTo(old);
	return file;
}

static void
member_write(SiftMemberships *m)
{
	sift_phase_visit(sift_resource_id(scope_cube_cut, member_write_visits, count));
	if (!m->sorted)
		qsort(m->items, m->n, sizeof(*m->items), member_cmp);
	if (m->file == NULL)
		m->file = member_file(m->cx);
	for (uint32 i = 0; i < m->n; i++)
	{
		uint64		value = membership_key(&m->items[i]);

		BufFileWrite(m->file, &value, sizeof(value));
	}
	m->n = 0;
	m->sorted = true;
	m->last_key = 0;
}

typedef struct MemberIdEntry
{
	int64		member;
	uint32		uid;
	char		status;
} MemberIdEntry;

#define SH_PREFIX	member_id_tab
#define SH_ELEMENT_TYPE MemberIdEntry
#define SH_KEY_TYPE int64
#define SH_KEY		member
#define SH_HASH_KEY(tb, key) murmurhash64((uint64) (key))
#define SH_EQUAL(tb, a, b) ((a) == (b))
#define SH_SCOPE	static inline
#define SH_DECLARE
#define SH_DEFINE
#include "lib/simplehash.h"

uint32
sift_sbld_run_uid(SiftMemberships *m, int64 member)
{
	bool		found = false;
	MemberIdEntry *me;

	if (m->no_uid || m->nuniq > 64)
		return UINT16_MAX;
	if (m->mtab == NULL)
		m->mtab = member_id_tab_create(m->cx, 32, NULL);
	me = member_id_tab_insert((struct member_id_tab_hash *) m->mtab, member, &found);
	if (!found)
	{
		if (m->nuniq == 64)
		{
			m->nuniq = 65;
			return UINT16_MAX;
		}
		me->uid = m->nuniq++;
	}
	return me->uid;
}

uint32
sift_sbld_run_put(SiftMemberships *m, uint32 start, uint32 len, uint32 uid, bool excluded)
{
	if (m->nruns == m->capruns)
	{
		uint32		ncap = m->capruns == 0 ? 64 : m->capruns * 2;

		m->runs = m->runs == NULL
			? MemoryContextAlloc(m->cx, ncap * sizeof(*m->runs))
			: repalloc(m->runs, ncap * sizeof(*m->runs));
		m->capruns = ncap;
	}
	m->runs[m->nruns] = (SiftMemberRun) {(uint16) start, (uint16) len, (uint16) (excluded ? 1 : 0), (uint16) uid};
	return m->nruns++;
}

void
sift_sbld_member_put(SiftMemberships *m, uint32 ord, uint32 run_idx, bool excluded)
{
	uint32		tagged = run_idx | (excluded ? 0 : MEMBER_INCLUDED);
	uint64		key = ((uint64) ord << 32) | (uint64) tagged;

	sift_phase_visit(sift_resource_id(scope_cube_cut, sbld_member_put_visits, count));
	if (m->total == 0)
	{
		m->items = MemoryContextAlloc(m->cx, MEMBER_RUN * sizeof(*m->items));
		m->cap = MEMBER_RUN;
		m->sorted = true;
		m->last_key = 0;
	}
	else if (m->n == m->cap)
		member_write(m);
	if (m->n > 0 && key < m->last_key)
		m->sorted = false;
	m->last_key = key;
	m->items[m->n++] = (SiftMembership) {(uint16) (ord >> 16), (uint16) ord, (uint16) (run_idx | (excluded ? 0 : (1U << 15)))};
	m->total++;
	m->row_total += m->runs != NULL ? m->runs[run_idx].len : 1;
}

static uint64
member_head(BufFile *file, MemberCursor *c)
{
	sift_phase_visit(sift_resource_id(scope_cube_cut, member_head_visits, count));
	if (c->pos == c->end)
		return UINT64_MAX;
	if (c->pos % MEMBER_PAGE == 0)
	{
		CHECK_FOR_INTERRUPTS();
		SIFT_INVARIANT(BufFileSeekBlock(file, c->pos / MEMBER_PAGE) == 0, "scope membership run: seek failed");
		BufFileReadExact(file, c->page, Min(MEMBER_PAGE, c->end - c->pos) * sizeof(uint64));
	}
	return c->page[c->pos % MEMBER_PAGE];
}

static void
member_merge(SiftMemberships *m, BufFile *out, uint64 *pages, uint64 first, uint64 width)
{
	MemberCursor left = {first, Min(first + width, m->total), pages};
	MemberCursor right = {left.end, Min(left.end + width, m->total), pages + MEMBER_PAGE};
	uint64		a = member_head(m->file, &left);
	uint64		b = member_head(m->file, &right);

	sift_phase_visit(sift_resource_id(scope_cube_cut, member_merge_visits, count));
	while (a != UINT64_MAX || b != UINT64_MAX)
	{
		MemberCursor *c = a <= b ? &left : &right;
		uint64	   *item = a <= b ? &a : &b;

		BufFileWrite(out, item, sizeof(*item));
		c->pos++;
		*item = member_head(m->file, c);
	}
}

void
sift_sbld_member_sort(SiftMemberships *m)
{
	sift_phase_visit(sift_resource_id(scope_cube_cut, sbld_member_sort_visits, count));
	if (m->file == NULL)
	{
		if (!m->sorted && m->total > 1)
			qsort(m->items, m->total, sizeof(*m->items), member_cmp);
	}
	else
	{
		uint64	   *pages;

		member_write(m);
		m->peak = MemoryContextMemAllocated(m->cx, false);
		pfree(m->items);
		m->items = NULL;
		pages = MemoryContextAlloc(m->cx, (Size) 2 * BLCKSZ);
		for (uint64 width = MEMBER_RUN; width < m->total; width *= 2)
		{
			BufFile    *out = member_file(m->cx);

			m->peak = Max(m->peak, MemoryContextMemAllocated(m->cx, false) + 2 * sizeof(MemberCursor));
			for (uint64 first = 0; first < m->total; first += 2 * width)
				member_merge(m, out, pages, first, width);
			BufFileClose(m->file);
			m->file = out;
		}
		pfree(pages);
		SIFT_INVARIANT(BufFileSeekBlock(m->file, 0) == 0, "scope membership run: rewind failed");
	}
	sift_sbld_member_next(m);
}

void
sift_sbld_member_next(SiftMemberships *m)
{
	sift_phase_visit(sift_resource_id(scope_cube_cut, sbld_member_next_visits, count));
	if (m->pos == m->total)
	{
		m->head = UINT64_MAX;
		return;
	}
	if (m->file == NULL)
		m->head = membership_key(&m->items[m->pos]);
	else
		BufFileReadExact(m->file, &m->head, sizeof(m->head));
	m->pos++;
}
