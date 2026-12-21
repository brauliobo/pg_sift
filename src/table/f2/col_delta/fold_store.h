#ifndef SIFT_FOLD_STORE_H
#define SIFT_FOLD_STORE_H

#include "storage/buffile.h"
#include "core/memtrack.h"
#include "core/bounds.h"

typedef struct FoldKey
{
	uint64		gen;
	uint64		start;
} FoldKey;

typedef struct FoldValue
{
	union
	{
		uint64		gen;
		uint64		bits;
		uint32		child;
	};
	uint32		granule;
	uint16		row;
	bool		placed;
} FoldValue;

typedef struct FoldEntry
{
	FoldKey		key;
	FoldValue	value;
} FoldEntry;

typedef struct FoldPage
{
	uint32		n;
	uint32		next;
	bool		leaf;
	FoldEntry	items[BLCKSZ / sizeof(FoldEntry) - 1];
} FoldPage;

typedef struct FoldStore
{
	uint32		root;
	uint32		count;
	uint32		cap;
	uint32		current;
	bool		dirty;
	BufFile    *file;
	FoldPage   *buffer;
	FoldPage   *pages[FLEXIBLE_ARRAY_MEMBER];
} FoldStore;

static inline FoldStore *
fold_store_new(void)
{
	Size		slice = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 16;
	uint32		cap = Min(slice / BLCKSZ, 256);
	FoldStore  *s = palloc0(offsetof(FoldStore, pages) + cap * sizeof(FoldPage *));

	sift_phase_visit(sift_resource_id(table_delta_maintenance, fold_store_new_visits, count));
	s->cap = cap;
	s->count = 1;
	s->pages[0] = palloc0(sizeof(FoldPage));
	s->pages[0]->leaf = true;
	return s;
}

static inline void
fold_store_free(FoldStore *s)
{
	sift_phase_visit(sift_resource_id(table_delta_maintenance, fold_store_free_visits, count));
	if (s == NULL)
		return;
	if (s->file)
	{
		BufFile    *file = s->file;

		s->file = NULL;
		BufFileClose(file);
		pfree(s->buffer);
	}
	for (uint32 i = 0; i < Min(s->cap, s->count); i++)
		pfree(s->pages[i]);
	pfree(s);
}

static inline void
fold_seek(FoldStore *s, uint32 i)
{
	SIFT_INVARIANT(BufFileSeek(s->file, 0, (off_t) (i - s->cap) * sizeof(FoldPage), SEEK_SET) == 0,
				   "could not seek in column delta fold storage");
}

/* A page pointer lasts until the next access. Append pages in order so a spill never seeks past EOF. */
static inline FoldPage *
fold_page(FoldStore *s, uint32 i, bool write)
{
	bool		fresh = i == s->count;

	sift_phase_visit(sift_resource_id(table_delta_maintenance, fold_page_visits, count));
	if (fresh)
		s->count++;
	if (i < s->cap)
	{
		if (fresh)
			s->pages[i] = palloc0(sizeof(FoldPage));
		return s->pages[i];
	}
	if (s->file == NULL)
	{
		s->file = BufFileCreateTemp(false);
		s->buffer = palloc(sizeof(FoldPage));
	}
	else if (s->current == i)
	{
		s->dirty |= write;
		return s->buffer;
	}
	else if (s->dirty)
	{
		fold_seek(s, s->current);
		BufFileWrite(s->file, s->buffer, sizeof(FoldPage));
	}
	s->current = i;
	s->dirty = write;
	if (fresh)
		memset(s->buffer, 0, sizeof(FoldPage));
	else
	{
		fold_seek(s, i);
		BufFileReadExact(s->file, s->buffer, sizeof(FoldPage));
	}
	return s->buffer;
}

static inline bool
fold_less(FoldKey a, FoldKey b)
{
	return a.gen != b.gen ? a.gen < b.gen : a.start < b.start;
}

static inline int
fold_lower(FoldPage *p, FoldKey key)
{
	int			lo = 0, hi = p->n;

	sift_phase_visit(sift_resource_id(table_delta_maintenance, fold_lower_visits, count));
	while (lo < hi)
	{
		int			mid = (lo + hi) / 2;

		if (fold_less(p->items[mid].key, key))
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

static inline void
fold_insert(FoldPage *p, int at, FoldEntry entry)
{
	memmove(p->items + at + 1, p->items + at, (p->n - at) * sizeof(FoldEntry));
	p->items[at] = entry;
	p->n++;
}

/* Internal keys are inclusive upper bounds. Split before descending so the parent always has room. */
static inline uint32
fold_split(FoldStore *s, uint32 parent, int at, uint32 left, FoldKey key)
{
	FoldPage   *p = fold_page(s, left, true);
	uint32		right = s->count;
	FoldPage   *copy = palloc0(sizeof(FoldPage));
	FoldKey		bound;

	sift_phase_visit(sift_resource_id(table_delta_maintenance, fold_split_visits, count));
	copy->leaf = p->leaf;
	copy->next = p->next;
	copy->n = p->n / 2;
	p->n -= copy->n;
	p->next = right;
	memcpy(copy->items, p->items + p->n, copy->n * sizeof(FoldEntry));
	bound = p->items[p->n - 1].key;
	*fold_page(s, right, true) = *copy;
	pfree(copy);
	p = fold_page(s, parent, true);
	p->items[at].value.child = right;
	fold_insert(p, at, (FoldEntry) {.key = bound,.value.child = left});
	return fold_less(bound, key) ? right : left;
}

static inline FoldValue *
fold_value(FoldStore *s, FoldKey key, bool create)
{
	uint32		id = s->root;
	FoldPage   *p = fold_page(s, id, create);
	int			at;

	sift_phase_visit(sift_resource_id(table_delta_maintenance, fold_value_visits, count));
	if (create && p->n == lengthof(p->items))
	{
		s->root = s->count;
		p = fold_page(s, s->root, true);
		fold_insert(p, 0, (FoldEntry) {.key = {PG_UINT64_MAX, PG_UINT64_MAX},.value.child = id});
		id = fold_split(s, s->root, 0, id, key);
		p = fold_page(s, id, create);
	}
	while (!p->leaf)
	{
		uint32		parent = id;

		at = fold_lower(p, key);
		id = p->items[at].value.child;
		p = fold_page(s, id, create);
		if (create && p->n == lengthof(p->items))
		{
			id = fold_split(s, parent, at, id, key);
			p = fold_page(s, id, create);
		}
	}
	at = fold_lower(p, key);
	if (at == p->n || fold_less(key, p->items[at].key))
	{
		if (!create)
			return NULL;
		fold_insert(p, at, (FoldEntry) {.key = key});
	}
	return &p->items[at].value;
}


extern void sift_col_delta_fold_apply_group(SiftRowBuf *rb, const SiftColDeltaPatch *p);

typedef struct Placed
{
	uint64		tid;
	uint64		part_gen;
	uint32		granule_id;
	uint16		row;
} Placed;

typedef struct Placement
{
	Placed	   *v;
	int			n;
} Placement;

extern bool sift_col_delta_fold_place_hashed(Relation rel, const SiftPartDesc *d, const SiftPart *part, const SiftGranuleDesc *dir, const uint64 *want, int nwant, Placement *pl);
#endif
