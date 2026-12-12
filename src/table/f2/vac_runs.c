#include "core/host.h"
#include "core/bounds.h"

#include "col/f2/compact/compact.h"
#include "core/cmp.h"
#include "table/f2/vac_runs.h"

static int
vac_age_cmp(const void *a, const void *b)
{
	const SiftPartDesc *x = a, *y = b;
	int			c = SIFT_CMP3(U64FromFullTransactionId(x->min_xid), U64FromFullTransactionId(y->min_xid));

	return c ? c : SIFT_CMP3(x->part_gen, y->part_gen);
}

static SiftVacKey
vac_key(const SiftPartDesc *part, uint64 xid, uint64 gen)
{
	SiftVacKey	key = {xid, gen, U64FromFullTransactionId(part->min_xid), part->part_gen};

	memcpy(key.lo, part->key_lo, sizeof(key.lo));
	return key;
}

static int
vac_compare(const SiftVacRuns *runs, const SiftVacKey *x, const SiftVacKey *y)
{
	int			c;

	if (runs->by_key)
		return memcmp(x->lo, y->lo, SIFT_BOUND_BYTES);
	c = SIFT_CMP3(x->xid, y->xid);
	if (!c)
		c = SIFT_CMP3(x->gen, y->gen);
	if (!c)
		c = SIFT_CMP3(x->part_gen != x->gen, y->part_gen != y->gen);
	if (!c)
		c = SIFT_CMP3(x->part_xid, y->part_xid);
	return c ? c : SIFT_CMP3(x->part_gen, y->part_gen);
}

static int
vac_item_compare(const SiftVacRuns *runs, const SiftVacItem *x, const SiftVacItem *y)
{
	SiftVacKey	a = vac_key(&x->part, x->xid, x->gen);
	SiftVacKey	b = vac_key(&y->part, y->xid, y->gen);

	return vac_compare(runs, &a, &b);
}

static void
vac_append(SiftVacRuns *runs, const SiftPartDesc *part, uint64 xid, uint64 gen)
{
	SiftVacKey	key = vac_key(part, xid, gen);
	int			i;

	if (!runs->runs || vac_compare(runs, &runs->last, &key) > 0)
		runs->runs++;
	i = (runs->runs - 1) % 2;
	if (runs->file[i] == NULL)
		runs->file[i] = sift_spool_pool(runs->pool);
	StaticAssertStmt(sizeof(SiftVacItem) == sizeof(*part) + 2 * sizeof(uint64), "vacuum record layout");
	sift_spool_write(runs->file[i], part, sizeof(*part));
	sift_spool_write(runs->file[i], &xid, sizeof(xid));
	sift_spool_write(runs->file[i], &gen, sizeof(gen));
	runs->last = key;
}

void
sift_vac_runs_add(SiftVacRuns *runs, SiftSourcePage *page)
{
	sift_phase_visit(sift_resource_id(table_vacuum_rewrite, vac_runs_add_visits, count));
	qsort(page->parts, page->n, sizeof(SiftPartDesc), vac_age_cmp);
	for (uint32 i = 0; i < page->n; i++)
	{
		const SiftPartDesc *d = &page->parts[i];

		runs->hosts |= d->nbytes >= SIFT_COMPACT_STRAY_BYTES;
		runs->strays |= d->nbytes < SIFT_COMPACT_STRAY_BYTES;
		vac_append(runs, d, U64FromFullTransactionId(d->min_xid), d->part_gen);
	}
}

typedef struct RunHead
{
	SiftVacItem item;
	SiftSpool  *file;
	uint64		left;
	bool		ready;
	bool		valid;
} RunHead;

static void
vac_run_next(const SiftVacRuns *runs, RunHead *h)
{
	SiftVacItem prev = h->item;

	h->ready = false;
	h->valid = h->left > 0;
	if (h->valid)
	{
		sift_spool_read(h->file, &h->item, sizeof(h->item));
		h->left--;
		h->ready = vac_item_compare(runs, &prev, &h->item) <= 0;
	}
}

/* Adjacent natural runs coalesce without a resident run directory. */
static SiftVacRuns
vac_merge_runs(SiftVacRuns *runs)
{
	sift_phase_visit(sift_resource_id(table_vacuum_rewrite, vac_merge_runs_visits, count));
	SiftVacRuns out = {.pool = runs->pool,.by_key = runs->by_key};
	RunHead		h[2] = {0};

	for (int i = 0; i < 2; i++)
	{
		h[i].file = runs->file[i];
		sift_spool_rewind(h[i].file);
		h[i].left = sift_spool_len(h[i].file) / sizeof(SiftVacItem);
		vac_run_next(runs, &h[i]);
	}
	for (;;)
	{
		CHECK_FOR_INTERRUPTS();
		while (h[0].ready || h[1].ready)
		{
			int			i = !h[0].ready || (h[1].ready && vac_item_compare(runs, &h[0].item, &h[1].item) > 0);

			vac_append(&out, &h[i].item.part, h[i].item.xid, h[i].item.gen);
			vac_run_next(runs, &h[i]);
		}
		for (int i = 0; i < 2; i++)
			h[i].ready = h[i].valid;
		if (!h[0].ready && !h[1].ready)
			break;
	}
	sift_spool_close(h[0].file);
	sift_spool_close(h[1].file);
	return out;
}

static SiftSpool *
vac_finish_sort(SiftVacRuns *runs)
{
	sift_phase_visit(sift_resource_id(table_vacuum_rewrite, vac_finish_sort_visits, count));
	uint32		passes = 0;

	while (runs->runs > 1)
	{
		*runs = vac_merge_runs(runs);
		passes++;
	}
	elog(DEBUG1, "sift vacuum merge: passes=%u", passes);
	if (runs->file[0])
		sift_spool_rewind(runs->file[0]);
	return runs->file[0];
}

/* A subtree covers a contiguous range of low keys. Its maximum high key excludes
 * ranges ending before a host. Removing a matched leaf gives the oldest host priority. */
typedef struct StrayRange
{
	uint8		lo[SIFT_BOUND_BYTES];
	uint8		hi[SIFT_BOUND_BYTES];
	bool		live;
} StrayRange;

typedef struct StrayTree
{
	SiftSpool  *parts;
	BufFile    *file;
	StrayRange *nodes;
	SiftVacRuns grouped;
	uint64		attached;
} StrayTree;

static void
vac_tree_node(StrayTree *tree, uint64 index, StrayRange *range, bool write)
{
	sift_phase_visit(sift_resource_id(table_vacuum_rewrite, vac_tree_node_visits, count));
	if (tree->nodes)
	{
		if (write)
			tree->nodes[index] = *range;
		else
			*range = tree->nodes[index];
		return;
	}
	SIFT_INVARIANT(BufFileSeek(tree->file, 0, index * sizeof(*range), SEEK_SET) == 0, "sift: could not seek in vacuum interval tree");
	if (write)
		BufFileWrite(tree->file, range, sizeof(*range));
	else
		BufFileReadExact(tree->file, range, sizeof(*range));
}

static StrayRange
vac_cover(StrayRange left, StrayRange right)
{
	if (!left.live)
		return right;
	if (right.live && memcmp(left.hi, right.hi, SIFT_BOUND_BYTES) < 0)
		memcpy(left.hi, right.hi, SIFT_BOUND_BYTES);
	return left;
}

/* Store subtrees in postorder, with 2*n-1 nodes per subtree, including leaves. */
static StrayRange
vac_build_tree(StrayTree *tree, uint64 first, uint64 n)
{
	StrayRange	range = {.live = true};

	if (n == 1)
	{
		SiftVacItem item;

		sift_spool_read(tree->parts, &item, sizeof(item));
		memcpy(range.lo, item.part.key_lo, SIFT_BOUND_BYTES);
		memcpy(range.hi, item.part.key_hi, SIFT_BOUND_BYTES);
	}
	else
	{
		StrayRange	left = vac_build_tree(tree, first, n / 2);
		StrayRange	right = vac_build_tree(tree, first + 2 * (n / 2) - 1, n - n / 2);

		range = vac_cover(left, right);
	}
	vac_tree_node(tree, first + 2 * n - 2, &range, true);
	return range;
}

static StrayRange
vac_attach(StrayTree *tree, const SiftVacItem *host, uint64 first, uint64 start, uint64 n)
{
	StrayRange	range;
	uint64		root = first + 2 * n - 2;

	vac_tree_node(tree, root, &range, false);
	if (!range.live || (host && (memcmp(host->part.key_hi, range.lo, SIFT_BOUND_BYTES) < 0 ||
								 memcmp(host->part.key_lo, range.hi, SIFT_BOUND_BYTES) > 0)))
		return range;
	if (n == 1)
	{
		SiftVacItem item;

		sift_spool_seek(tree->parts, start * sizeof(item));
		sift_spool_read(tree->parts, &item, sizeof(item));
		if (host)
		{
			tree->attached++;
			item.xid = host->xid;
			item.gen = host->gen;
		}
		vac_append(&tree->grouped, &item.part, item.xid, item.gen);
		range.live = false;
	}
	else
	{
		StrayRange	left = vac_attach(tree, host, first, start, n / 2);
		StrayRange	right = vac_attach(tree, host, first + 2 * (n / 2) - 1, start + n / 2, n - n / 2);

		range = vac_cover(left, right);
	}
	vac_tree_node(tree, root, &range, true);
	return range;
}

SiftSpool *
sift_vac_runs_finish(SiftVacRuns *runs)
{
	sift_phase_visit(sift_resource_id(table_vacuum_rewrite, vac_runs_finish_visits, count));
	bool		mixed = runs->hosts && runs->strays;
	SiftSpool  *ordered = vac_finish_sort(runs);
	SiftVacRuns strays = {.pool = runs->pool,.by_key = true};
	StrayTree	tree = {.grouped.pool = runs->pool};
	uint64		n;

	if (!mixed)
		return ordered;
	for (uint64 at = 0; at < sift_spool_len(ordered); at += sizeof(SiftVacItem))
	{
		SiftVacItem item;

		sift_spool_read(ordered, &item, sizeof(item));
		if (item.part.nbytes < SIFT_COMPACT_STRAY_BYTES)
			vac_append(&strays, &item.part, item.xid, item.gen);
	}
	tree.parts = vac_finish_sort(&strays);
	n = sift_spool_len(tree.parts) / sizeof(SiftVacItem);
	if (2 * n - 1 <= 16 * 1024 / sizeof(StrayRange))
		tree.nodes = palloc_array(StrayRange, (Size) 2 * n - 1);
	else
		tree.file = BufFileCreateTemp(false);
	vac_build_tree(&tree, 0, n);
	sift_spool_rewind(ordered);
	for (uint64 at = 0; at < sift_spool_len(ordered); at += sizeof(SiftVacItem))
	{
		SiftVacItem item;

		CHECK_FOR_INTERRUPTS();
		sift_spool_read(ordered, &item, sizeof(item));
		if (item.part.nbytes >= SIFT_COMPACT_STRAY_BYTES)
		{
			vac_append(&tree.grouped, &item.part, item.xid, item.gen);
			uint64		previous = tree.attached;

			vac_attach(&tree, &item, 0, 0, n);
			if (tree.attached != previous)
				elog(DEBUG1, "sift vacuum host: generation=%llu attached=%llu", (unsigned long long) item.gen, (unsigned long long) (tree.attached - previous));
		}
	}
	vac_attach(&tree, NULL, 0, 0, n);
	elog(DEBUG1, "sift vacuum attachments: strays=%llu attached=%llu", (unsigned long long) n, (unsigned long long) tree.attached);
	sift_spool_close(ordered);
	sift_spool_close(tree.parts);
	if (tree.file)
		BufFileClose(tree.file);
	else
		pfree(tree.nodes);
	return vac_finish_sort(&tree.grouped);
}
