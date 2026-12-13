#include "postgres.h"
#include "core/bounds.h"

#include "agg/order/bsort.h"
#include "col/f2/derived/ledger_dir.h"
#include "core/f2/chain_io.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/spool.h"

#define GRANULE_DIR_MAGIC UINT32_C(0x50474431)
#define GRANULE_DIR_LEVELS 4

typedef struct GranuleDirPage
{
	uint32 magic;
	uint16 level;
	uint16 n;
	uint32 crc32c;
	uint32 ordinal;
	SiftDerivedLinkHeader root;
	char entries[FLEXIBLE_ARRAY_MEMBER];
} GranuleDirPage;

StaticAssertDecl(sizeof(SiftDerivedRecord) == 384, "granule directory record must be 384 bytes");
StaticAssertDecl(offsetof(GranuleDirPage, crc32c) == SIFT_PAGE_CRC_OFF, "granule directory CRC offset");

#define DIR_HEADER offsetof(GranuleDirPage, entries)
#define LEAF_CAP ((SIFT_PAGE_PAYLOAD - DIR_HEADER) / sizeof(SiftDerivedRecord))
#define BRANCH_CAP ((SIFT_PAGE_PAYLOAD - DIR_HEADER) / sizeof(BlockNumber))

typedef struct DirShape
{
	int nrecords;
	int levels;
	int npages;
	int count[GRANULE_DIR_LEVELS];
	int offset[GRANULE_DIR_LEVELS];
} DirShape;

static DirShape
shape_of(int n)
{
	DirShape shape = {.nrecords = n,.levels = 1,.count = {Max(1, (n + LEAF_CAP - 1) / LEAF_CAP)}};

	for (int k = 0;; k++)
	{
		shape.offset[k] = shape.npages;
		shape.npages += shape.count[k];
		if (shape.count[k] == 1)
			return shape;
		SIFT_INVARIANT(k + 1 < GRANULE_DIR_LEVELS, "granule directory levels fit the record limit");
		shape.count[k + 1] = (shape.count[k] + BRANCH_CAP - 1) / BRANCH_CAP;
		shape.levels++;
	}
}

static int
entry_count(const DirShape *shape, int level, int at)
{
	return level == 0 ? Min(LEAF_CAP, shape->nrecords - at * LEAF_CAP) :
		Min(BRANCH_CAP, shape->count[level - 1] - at * BRANCH_CAP);
}

static void
read_node(Relation index, BlockNumber blk, uint64 gen, const DirShape *shape, SiftDerivedLedger *ledger,
		  int level, int at, bool header_only, SiftDerivedRecord *first)
{
	PGAlignedBlock image;
	const bool root = level == shape->levels - 1;
	const int n = entry_count(shape, level, at);
	const Size bytes = n * (level == 0 ? sizeof(SiftDerivedRecord) : sizeof(BlockNumber));
	Buffer buf = sift_blk_read(index, blk, BUFFER_LOCK_SHARE);
	const GranuleDirPage *page = (const GranuleDirPage *) SiftPageGetData(image.data);

	memcpy(image.data, BufferGetPage(buf), BLCKSZ);
	UnlockReleaseBuffer(buf);
	sift_page_expect(index, image.data, blk, SIFT_PT_DERIVED_LINK, root ? gen : 0, 0);
	if (!sift_page_sum_ok(image.data) || page->magic != GRANULE_DIR_MAGIC || page->level != level ||
		page->ordinal != at || page->n != n || SiftPageGetUsed(image.data) != DIR_HEADER + bytes ||
		(root && (page->root.link_mode < SIFT_DERIVED_PART_1TO1 || page->root.link_mode > SIFT_DERIVED_GRANULE_LINKS ||
				  page->root.derived_state < SIFT_DERIVED_BUILDING || page->root.derived_state > SIFT_DERIVED_STALE)))
		SIFT_CORRUPT(index, "Block %u has an invalid preaggregate granule directory page.", blk);
	if (root)
		ledger->header = page->root;
	if (header_only && first == NULL)
		return;
	if (!header_only)
		ledger->blocks[shape->offset[level] + at] = blk;
	if (level == 0)
	{
		if (ledger->input != NULL)
			sift_spool_write(ledger->input, page->entries, bytes);
		else if (!header_only)
			memcpy(ledger->records + at * LEAF_CAP, page->entries, bytes);
		else if (n != 0)
			memcpy(first, page->entries, sizeof(*first));
	}
	else
		for (int i = 0; i < (header_only ? 1 : n); i++)
		{
			BlockNumber child;

			memcpy(&child, page->entries + i * sizeof(child), sizeof(child));
			read_node(index, child, gen, shape, ledger, level - 1, at * BRANCH_CAP + i, header_only, first);
		}
}

static void
check_record(Relation index, const SiftDerivedLedger *ledger, const SiftDerivedRecord *r, const SiftDerivedRecord *prev, bool packed)
{
	const uint64 granule = prev != NULL && r->link.src_gen == prev->link.src_gen ?
		(uint64) prev->granule + sift_derived_granule_span(prev) : 0;
	const uint32 span = sift_derived_granule_span(r);
	const bool single = (r->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) != 0;

	if (ledger->header.link_mode != SIFT_DERIVED_GRANULE_LINKS)
	{
		if (r->link.src_gen == 0 || r->link.derived_gen != r->part.part_gen ||
			(prev != NULL && (sift_derived_record_cmp(ledger, prev, r) >= 0 ||
			 (prev->link.src_gen == r->link.src_gen &&
			  (!prev->link.derived_gen || ledger->header.link_mode == SIFT_DERIVED_PART_1TO1)))))
			SIFT_CORRUPT(index, "An invalid record is in the derived directory.");
		return;
	}
	if (r->link.src_gen == 0 || r->link.derived_gen != r->part.part_gen ||
		(!single && !packed) || (single && r->link.derived_gen != 0 && r->part.ngranules != 1) ||
		span == 0 || r->granule != granule || granule + span > PG_UINT32_MAX ||
		(prev != NULL && sift_derived_record_cmp(ledger, prev, r) >= 0))
		SIFT_CORRUPT(index, "An invalid record is in the preaggregate granule directory.");
}

void
sift_derived_dir_read(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger, bool header_only,
					 SiftDerivedRecord *first)
{
	const uint32 n = meta->nderived_links;
	const bool packed = (meta->common.compat_flags & SIFT_F21_PREAGG_GRANULE_RANGES) != 0;
	DirShape shape;

	if (n > MaxAllocSize / sizeof(SiftDerivedRecord))
		SIFT_CORRUPT(index, "The preaggregate granule directory has too many records.");
	shape = shape_of((int) n);
	if (!header_only)
	{
		/* check-memory: allow the records and directory pages named by the anchor */
		ledger->directory = true;
		if (ledger->input == NULL)
			ledger->records = palloc_array(SiftDerivedRecord, Max(n, 1));
		ledger->blocks = palloc_array(BlockNumber, shape.npages);
		ledger->nblocks = shape.npages;
	}
	read_node(index, meta->derived_link_blk, meta->derived_link_gen, &shape, ledger, shape.levels - 1, 0, header_only, first);
	if (header_only)
	{
		if (first != NULL && n > 0)
			check_record(index, ledger, first, NULL, packed);
		return;
	}
	SiftDerivedRecord pair[2];

	ledger->n = n;
	if (ledger->input != NULL)
		sift_spool_rewind(ledger->input);
	for (uint32 i = 0; i < n; i++)
		check_record(index, ledger, sift_derived_get(ledger, i, &pair[i % 2]), i ? &pair[1 - i % 2] : NULL, packed);
}

typedef struct PendingPart
{
	uint64 gen;
	BlockNumber block;
} PendingPart;

void
sift_derived_output_put(SiftDerivedOutput *out, const SiftDerivedRecord *r)
{
#ifdef SIFT_TESTING
	sift_link_streamed++;
#endif
	if (out->pending != NULL && r->link.derived_gen != 0)
	{
		const PendingPart part = {r->part.part_gen, r->part.header_blk};

		sift_spool_write(out->pending, &part, sizeof(part));
		out->written++;
	}
	if (out->records != NULL)
		sift_spool_write(out->records, r, sizeof(*r));
	else
		sift_bsort_put_raw(out->sort, r->link.src_gen, r, sizeof(*r));
}

void
sift_derived_output_end(SiftDerivedBuild *build)
{
	sift_phase_visit(sift_resource_id(col_derived_schedule, derived_output_end_visits, count));
	SiftDerivedOutput *out = build->ledger.output;

	if (out->pending != NULL && build->guard.armed)
	{
		MemoryContext cleanup = sift_mem_allocset_create(CurrentMemoryContext, "sift unpublished granule");
		MemoryContext old = MemoryContextSwitchTo(cleanup);

		sift_spool_rewind(out->pending);
		for (int i = 0; i < out->written; i++)
		{
			PendingPart part;

			sift_spool_read(out->pending, &part, sizeof(part));
			sift_fsm_release_part_quiet(build->guard.rel, part.block, part.gen, SIFT_DERIVED_PART_ID);
			MemoryContextReset(cleanup);
		}
		MemoryContextSwitchTo(old);
		MemoryContextDelete(cleanup);
	}
	if (out->pending != NULL)
		sift_spool_close(out->pending);
	if (out->records != NULL)
		sift_spool_close(out->records);
	if (out->sort != NULL)
		sift_bsort_end(out->sort);
}

typedef struct DirWrite
{
	const SiftDerivedLedger *ledger;
	const DirShape *shape;
	const BlockNumber *blocks;
	int level;
	const int *ordinals;
	const void *leaf;
	uint64 gen;
} DirWrite;

static const void *
node_items(const SiftDerivedLedger *ledger, const DirShape *shape, const BlockNumber *blocks, int level, int at)
{
	return level == 0 ? (const void *) (ledger->records + at * LEAF_CAP) :
		(const void *) (blocks + shape->offset[level - 1] + at * BRANCH_CAP);
}

static void
fill_node(char *image, int p, const BlockNumber *blocks, int nblocks, void *arg)
{
	sift_phase_visit(sift_resource_id(col_derived_schedule, fill_node_visits, count));
	const DirWrite *w = arg;
	const int at = w->ordinals[p];
	const int n = entry_count(w->shape, w->level, at);
	const Size bytes = n * (w->level == 0 ? sizeof(SiftDerivedRecord) : sizeof(BlockNumber));
	GranuleDirPage *page;

	sift_page_init_part(image, SIFT_PT_DERIVED_LINK, w->gen, 0);
	page = (GranuleDirPage *) SiftPageGetData(image);
	page->magic = GRANULE_DIR_MAGIC;
	page->level = w->level;
	page->n = n;
	page->ordinal = at;
	if (w->level == w->shape->levels - 1)
		page->root = w->ledger->header;
	if (w->leaf != NULL)
		memcpy(page->entries, w->leaf, bytes);
	else if (w->level == 0 && w->ledger->output != NULL)
		for (int i = 0; i < n; i++)
		{
			const uint8 *record;
			uint32 len;
			const bool found = sift_bsort_next_raw(w->ledger->output->sort, &record, &len);

			SIFT_INVARIANT(found && len == sizeof(SiftDerivedRecord),
						   "read a sorted granule directory record");
			memcpy(page->entries + i * len, record, len);
		}
	else if (n != 0)
		memcpy(page->entries, node_items(w->ledger, w->shape, w->blocks, w->level, at), bytes);
	SiftPageSetUsed(image, DIR_HEADER + bytes);
	sift_page_seal(image);
}

BlockNumber
sift_derived_dir_write(Relation index, const SiftDerivedLedger *ledger, const SiftDerivedLedger *previous, uint64 gen,
					   SiftUncommittedGuard *guard, BlockNumber **blocks, int *nblocks)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, derived_dir_write_visits, count));
	const DirShape shape = shape_of(ledger->n);
	const DirShape old = previous != NULL && previous->directory ?
		shape_of(previous->n) : (DirShape) {0};
	/* check-memory: allow one block reference per directory page */
	BlockNumber *pages = palloc_array(BlockNumber, shape.npages);
	DirWrite w = {.ledger = ledger,.shape = &shape,.blocks = pages,.gen = gen};

	SiftDerivedRecord *leaf = ledger->output != NULL && ledger->output->records != NULL ?
		palloc_array(SiftDerivedRecord, LEAF_CAP) : NULL;
	SiftDerivedRecord *before = previous != NULL && previous->input != NULL ?
		palloc_array(SiftDerivedRecord, LEAF_CAP) : NULL;

	if (leaf != NULL)
		sift_spool_rewind(ledger->output->records);
	for (int level = 0; level < shape.levels; level++)
	{
		BlockNumber pending[64];
		int ordinals[lengthof(pending)];
		int nwrites = 0;

		const bool streaming = level == 0 && ledger->output != NULL;

		w.leaf = level == 0 ? leaf : NULL;
		w.level = level;
		w.ordinals = ordinals;
		for (int at = 0; at < shape.count[level]; at++)
		{
			BlockNumber *out = &pages[shape.offset[level] + at];
			const int n = entry_count(&shape, level, at);
			const Size bytes = n * (level == 0 ? sizeof(SiftDerivedRecord) : sizeof(BlockNumber));

			if (w.leaf != NULL)
				sift_spool_read(ledger->output->records, leaf, bytes);
			if (level + 1 < Min(shape.levels, old.levels) && at < old.count[level] &&
				n == entry_count(&old, level, at))
			{
				const void *items = w.leaf != NULL ? w.leaf : node_items(ledger, &shape, pages, level, at);
				const void *prior;

				if (level == 0 && before != NULL)
				{
					sift_spool_seek(previous->input, at * LEAF_CAP * sizeof(*before));
					sift_spool_read(previous->input, before, bytes);
					prior = before;
				}
				else
					prior = node_items(previous, &old, previous->blocks, level, at);
				if (memcmp(items, prior, bytes) == 0)
				{
#ifdef SIFT_TESTING
					sift_link_reused++;
#endif
					*out = previous->blocks[old.offset[level] + at];
					continue;
				}
			}
			*out = pending[nwrites] = sift_uncommitted_guard_alloc_meta(guard, index);
			ordinals[nwrites] = at;
			nwrites++;
			/* The page writer fills a batch backwards. A streamed leaf consumes its input in ordinal order. */
			if (streaming || nwrites == lengthof(pending))
			{
				sift_f2_pages_write(index, pending, nwrites, fill_node, &w);
				nwrites = 0;
			}
		}
		if (nwrites > 0)
			sift_f2_pages_write(index, pending, nwrites, fill_node, &w);
	}
	*blocks = pages;
	*nblocks = shape.npages;
	return pages[shape.npages - 1];
}
