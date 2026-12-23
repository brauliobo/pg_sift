#include "postgres.h"

#ifdef SIFT_HAVE_LZ4
#include <lz4.h>
#endif

#include "col/f2/derived/ledger_dir_int.h"
#include "core/f2/chain_io.h"
#include "core/page_io.h"

typedef struct EpochPage
{
	uint32		magic;
	uint32		n;
	uint32		crc32c;
	BlockNumber next;
	SiftDerivedEpoch items[FLEXIBLE_ARRAY_MEMBER];
} EpochPage;

#define EPOCH_TREE_FLAG_LZ4		(UINT16_C(1) << 0)

typedef struct EpochTreePage
{
	uint32		magic;
	uint16		level;
	uint16		n;
	uint32		crc32c;
	uint16		flags;
	uint16		reserved;
	char		entries[FLEXIBLE_ARRAY_MEMBER];
} EpochTreePage;

typedef struct EpochBranchEntry
{
	uint64		max_src_gen;
	BlockNumber child_blk;
	uint32		subtree_count;
} EpochBranchEntry;

StaticAssertDecl(offsetof(EpochTreePage, crc32c) == SIFT_PAGE_CRC_OFF, "EpochTreePage CRC offset");
StaticAssertDecl(offsetof(EpochTreePage, entries) == 16, "EpochTreePage header must be 16 bytes");
StaticAssertDecl(sizeof(EpochBranchEntry) == 16, "EpochBranchEntry must be 16 bytes");

#define EPOCH_CAP ((SIFT_PAGE_PAYLOAD - offsetof(EpochPage, items)) / sizeof(SiftDerivedEpoch))
#define EPOCH_TREE_HDR offsetof(EpochTreePage, entries)
#define EPOCH_TREE_PAYLOAD (SIFT_PAGE_PAYLOAD - EPOCH_TREE_HDR)
#define EPOCH_TREE_LEAF_CAP (EPOCH_TREE_PAYLOAD / sizeof(SiftDerivedEpoch))
#define EPOCH_TREE_LZ4_CAP 1024
#define EPOCH_TREE_BRANCH_CAP (EPOCH_TREE_PAYLOAD / sizeof(EpochBranchEntry))
#define EPOCH_TREE_LEVELS 3

StaticAssertDecl(EPOCH_TREE_LEAF_CAP == 254, "EpochTree leaf capacity must be 254");

int
sift_derived_epoch_pages(uint32 n)
{
	return (n + EPOCH_CAP - 1) / EPOCH_CAP;
}

int
sift_derived_epoch_tree_max_pages(uint32 n)
{
	if (n == 0)
		return 0;
	int			leaves = 2 * Max(1, (int) ((n + EPOCH_TREE_LEAF_CAP - 1) / EPOCH_TREE_LEAF_CAP));
	int			total = leaves;
	int			cur = leaves;

	while (cur > 1)
	{
		cur = (cur + (int) EPOCH_TREE_BRANCH_CAP - 1) / (int) EPOCH_TREE_BRANCH_CAP;
		total += cur;
	}
	return total;
}

uint64
sift_derived_epoch_digest(const SiftDerivedEpoch *epochs, uint32 count)
{
	if (count == 0 || epochs == NULL)
		return 0;
	uint32		lo = sift_crc32c(epochs, (Size) count * sizeof(*epochs));
	uint64		h = ((uint64) count << 32) ^ (uint64) lo ^ UINT64CONST(0x9e3779b97f4a7c15);

	for (uint32 i = 0; i < count; i++)
	{
		uint64		x = epochs[i].src_gen ^
			(epochs[i].dv_gen * UINT64CONST(0xbf58476d1ce4e5b9)) ^
			(epochs[i].ndead * UINT64CONST(0x94d049bb133111eb)) ^
			(((uint64) epochs[i].part_id << 32) | epochs[i].settled);

		h ^= x + UINT64CONST(0x9e3779b97f4a7c15) + (h << 6) + (h >> 2);
	}
	return h != 0 ? h : 1;
}

Size
sift_derived_inline_epochs(const SiftDerivedWatermark *mark)
{
	return BlockNumberIsValid(mark->head) ? 0 : mark->count * sizeof(SiftDerivedEpoch);
}

bool
sift_derived_read_epochs(Relation index, const SiftDerivedWatermark *mark,
						 const SiftDerivedEpoch *check, SiftDerivedLedger *ledger)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, read_epochs_visits, count));
	const int	npages = sift_derived_epoch_pages(mark->count);
	const int	base_blk = ledger != NULL ? ledger->nblocks : 0;
	BlockNumber blk = mark->head;
	bool		same = true;
	bool		rev = false;

	if (ledger != NULL)
	{
		ledger->nblocks += npages;
		ledger->epochs_rev = false;
	}
	for (int step = 0; step < npages; step++)
	{
		PGAlignedBlock image;
#ifdef SIFT_TESTING
		sift_test_epoch_pages_read++;
#endif
		Buffer		buf = sift_blk_read(index, blk, BUFFER_LOCK_SHARE);
		const EpochPage *page = (const EpochPage *) SiftPageGetData(image.data);

		memcpy(image.data, BufferGetPage(buf), BLCKSZ);
		UnlockReleaseBuffer(buf);
		sift_page_expect(index, image.data, blk, SIFT_PT_DERIVED_LINK, 0, 0);
		if (step == 0)
		{
			if (page->magic == EPOCH_REV_MAGIC)
			{
				rev = true;
				if (ledger != NULL)
					ledger->epochs_rev = true;
			}
			else if (page->magic != EPOCH_MAGIC)
				SIFT_CORRUPT(index, "Block %u has an invalid derived validation page.", blk);
		}
		const int	p = rev ? (npages - 1 - step) : step;
		const uint32 at = (uint32) p * EPOCH_CAP;
		const uint32 n = Min(mark->count - at, EPOCH_CAP);
		const Size	bytes = n * sizeof(SiftDerivedEpoch);
		const uint32 expected_magic = rev ? EPOCH_REV_MAGIC : EPOCH_MAGIC;

		if (!sift_page_sum_ok(image.data) || page->magic != expected_magic || page->n != n ||
			SiftPageGetUsed(image.data) != offsetof(EpochPage, items) + bytes ||
			BlockNumberIsValid(page->next) != (step + 1 < npages))
			SIFT_CORRUPT(index, "Block %u has an invalid derived validation page.", blk);
		if (ledger != NULL)
		{
			ledger->blocks[base_blk + p] = blk;
			memcpy(ledger->epochs + at, page->items, bytes);
		}
		if (check != NULL && memcmp(check + at, page->items, bytes))
			same = false;
		blk = page->next;
	}
	return same;
}

typedef struct EpochShape
{
	int			nitems;
	int			levels;
	int			npages;
	int			count[EPOCH_TREE_LEVELS];
	int			offset[EPOCH_TREE_LEVELS];
	int		   *end;
	int		   *prior;
} EpochShape;

static EpochShape
epoch_shape_of(int nitems, int leaves, int *end, int *prior)
{
	EpochShape	shape = {.nitems = nitems, .end = end, .prior = prior};

	sift_derived_tree_shape_levels((int) EPOCH_TREE_BRANCH_CAP, EPOCH_TREE_LEVELS, leaves,
								   shape.count, shape.offset, &shape.levels, &shape.npages);
	return shape;
}

static int
epoch_leaf_start(const EpochShape *shape, int at)
{
	return shape->end == NULL ? at * (int) EPOCH_TREE_LEAF_CAP : at == 0 ? 0 : shape->end[at - 1];
}

static int
epoch_entry_count(const EpochShape *shape, int level, int at)
{
	if (level == 0 && shape->end != NULL)
		return shape->end[at] - epoch_leaf_start(shape, at);
	return level == 0 ? Min((int) EPOCH_TREE_LEAF_CAP, shape->nitems - at * (int) EPOCH_TREE_LEAF_CAP) :
		Min((int) EPOCH_TREE_BRANCH_CAP, shape->count[level - 1] - at * (int) EPOCH_TREE_BRANCH_CAP);
}

typedef struct EpochTreeRead
{
	Relation	index;
	const SiftDerivedEpoch *check;
	SiftDerivedLedger *ledger;
	uint32		total_count;
	uint32		read_count;
	uint32		expected_pages;
	uint32		visited_pages;
	int			base_blk;
	int			nleaves;
	int			max_leaves;
	int		   *leaf_end;
	BlockNumber *level_blks[EPOCH_TREE_LEVELS];
	int			level_n[EPOCH_TREE_LEVELS];
	int			level_cap[EPOCH_TREE_LEVELS];
	SiftDerivedEpoch prev_epoch;
	bool		has_prev_epoch;
	bool		same;
} EpochTreeRead;

static void
epoch_tree_record_blk(EpochTreeRead *r, int level, BlockNumber blk)
{
	if (r->ledger == NULL)
		return;
	if (r->level_n[level] == r->level_cap[level])
	{
		int			ncap = Max(r->level_cap[level] * 2, 8);

		/* check-memory: allow one block reference per EpochTree page */
		r->level_blks[level] = r->level_blks[level] != NULL ?
			repalloc_array(r->level_blks[level], BlockNumber, ncap) :
			palloc_array(BlockNumber, ncap);
		r->level_cap[level] = ncap;
	}
	r->level_blks[level][r->level_n[level]++] = blk;
}

static void
read_epoch_tree_node(EpochTreeRead *r, BlockNumber blk, int level, uint32 expected_sub)
{
	PGAlignedBlock image;
#ifdef SIFT_TESTING
	sift_test_epoch_pages_read++;
#endif
	Buffer		buf = sift_blk_read(r->index, blk, BUFFER_LOCK_SHARE);
	const EpochTreePage *page = (const EpochTreePage *) SiftPageGetData(image.data);

	memcpy(image.data, BufferGetPage(buf), BLCKSZ);
	UnlockReleaseBuffer(buf);
	sift_page_expect(r->index, image.data, blk, SIFT_PT_DERIVED_LINK, 0, 0);
	const int	n = page->n;
	const bool	is_lz4 = (page->flags & EPOCH_TREE_FLAG_LZ4) != 0;
	const Size	esz = level == 0 ? sizeof(SiftDerivedEpoch) : sizeof(EpochBranchEntry);
	const int	cap = level == 0 ? (is_lz4 ? EPOCH_TREE_LZ4_CAP : (int) EPOCH_TREE_LEAF_CAP) : (int) EPOCH_TREE_BRANCH_CAP;
	const Size	raw_bytes = (Size) n * esz;
	const Size	used = SiftPageGetUsed(image.data);

	if (!sift_page_sum_ok(image.data) || page->magic != EPOCH_TREE_MAGIC ||
		page->level != level || (page->flags & ~EPOCH_TREE_FLAG_LZ4) != 0 ||
		page->reserved != 0 || n == 0 || n > cap ||
		(is_lz4 && level != 0) ||
		used <= EPOCH_TREE_HDR || used > SIFT_PAGE_PAYLOAD ||
		(!is_lz4 && used != EPOCH_TREE_HDR + raw_bytes))
		SIFT_CORRUPT(r->index, "Block %u has an invalid Format 2.5 EpochTree page.", blk);
	if (++r->visited_pages > r->expected_pages)
		SIFT_CORRUPT(r->index, "EpochTree at block %u exceeds its recorded page count.", blk);
	epoch_tree_record_blk(r, level, blk);

	if (level == 0)
	{
		const SiftDerivedEpoch *decoded = (const SiftDerivedEpoch *) page->entries;
		SiftDerivedEpoch *lz4_buf = NULL;

		if (expected_sub != 0 && (uint32) n != expected_sub)
			SIFT_CORRUPT(r->index, "Block %u has an EpochTree leaf count mismatch.", blk);
		if (r->read_count + (uint32) n > r->total_count)
			SIFT_CORRUPT(r->index, "Block %u exceeds the EpochTree entry count.", blk);
		if (is_lz4)
		{
#ifdef SIFT_HAVE_LZ4
			const int	clen = (int) (used - EPOCH_TREE_HDR);

			lz4_buf = palloc_array(SiftDerivedEpoch, n);
			if (LZ4_decompress_safe(page->entries, (char *) lz4_buf, clen, (int) raw_bytes) != (int) raw_bytes)
				SIFT_CORRUPT(r->index, "Block %u has a corrupted LZ4 Format 2.5 EpochTree leaf.", blk);
			decoded = lz4_buf;
#else
			SIFT_CORRUPT(r->index, "Block %u requires LZ4 support for Format 2.5 EpochTree.", blk);
#endif
		}
		for (int i = 0; i < n; i++)
		{
			if (r->has_prev_epoch && sift_derived_epoch_cmp(&r->prev_epoch, &decoded[i]) >= 0)
				SIFT_CORRUPT(r->index, "Block %u has unordered Format 2.5 EpochTree entries.", blk);
			r->prev_epoch = decoded[i];
			r->has_prev_epoch = true;
		}
		if (r->ledger != NULL)
		{
			memcpy(r->ledger->epochs + r->read_count, decoded, raw_bytes);
			if (r->nleaves == r->max_leaves)
			{
				r->max_leaves = Max(r->max_leaves * 2, 8);
				/* check-memory: allow one leaf boundary per EpochTree leaf */
				r->leaf_end = r->leaf_end != NULL ?
					repalloc_array(r->leaf_end, int, r->max_leaves) :
					palloc_array(int, r->max_leaves);
			}
			r->leaf_end[r->nleaves++] = (int) (r->read_count + (uint32) n);
		}
		if (r->check != NULL && memcmp(r->check + r->read_count, decoded, raw_bytes) != 0)
			r->same = false;
		if (lz4_buf != NULL)
			pfree(lz4_buf);
		r->read_count += (uint32) n;
		return;
	}

	const EpochBranchEntry *entries = (const EpochBranchEntry *) page->entries;
	uint64		sum = 0;

	for (int i = 0; i < n; i++)
	{
		if (!BlockNumberIsValid(entries[i].child_blk) || entries[i].subtree_count == 0)
			SIFT_CORRUPT(r->index, "Block %u has an invalid Format 2.5 EpochTree branch entry.", blk);
		/*
		 * Epochs are ordered by (part_id, src_gen) and EpochBranchEntry stores
		 * only max_src_gen, so separators legitimately decrease across partitions;
		 * strict (part_id, src_gen) order is checked across decoded leaf entries.
		 */
		sum += entries[i].subtree_count;
	}
	if (expected_sub != 0 && sum != (uint64) expected_sub)
		SIFT_CORRUPT(r->index, "Block %u has an EpochTree branch count mismatch.", blk);
	for (int i = 0; i < n; i++)
		read_epoch_tree_node(r, entries[i].child_blk, level - 1, entries[i].subtree_count);
}

bool
sift_derived_read_epoch_tree(Relation index, const SiftDerivedWatermark *mark,
							 uint16 levels, uint32 expected_pages,
							 const SiftDerivedEpoch *check, SiftDerivedLedger *ledger)
{
	if (levels == 0 || levels > EPOCH_TREE_LEVELS || expected_pages == 0 || !BlockNumberIsValid(mark->head))
		SIFT_CORRUPT(index, "Invalid Format 2.5 EpochTree anchor.");

	EpochTreeRead r = {
		.index = index,
		.check = check,
		.ledger = ledger,
		.total_count = mark->count,
		.expected_pages = expected_pages,
		.base_blk = ledger != NULL ? ledger->nblocks : 0,
		.same = true
	};

	read_epoch_tree_node(&r, mark->head, (int) levels - 1, mark->count);
	if (r.read_count != mark->count || r.visited_pages != expected_pages)
		SIFT_CORRUPT(index, "Format 2.5 EpochTree totals disagree with its root.");
	if (ledger != NULL)
	{
		int			pos = r.base_blk;

		for (int lv = 0; lv < (int) levels; lv++)
		{
			memcpy(ledger->blocks + pos, r.level_blks[lv], (Size) r.level_n[lv] * sizeof(BlockNumber));
			pos += r.level_n[lv];
			pfree(r.level_blks[lv]);
		}
		ledger->nblocks = pos;
		ledger->epoch_nleaves = r.nleaves;
		ledger->epoch_leaf_end = r.leaf_end;
	}
	return r.same;
}

bool
sift_derived_epochs_current(Relation index, const SiftDerivedLedger *ledger, const SiftDerivedLedger *check)
{
	const SiftDerivedWatermark *mark = &ledger->validated;

	if (!mark->version || mark->count != check->validated.count)
		return false;
	if (ledger->epochs)
		return memcmp(ledger->epochs, check->epochs, mark->count * sizeof(*ledger->epochs)) == 0;
	if (ledger->v4 && ledger->epoch_digest != 0)
		return ledger->epoch_digest == sift_derived_epoch_digest(check->epochs, check->validated.count);
	if (ledger->v4 && BlockNumberIsValid(mark->head))
		return sift_derived_read_epoch_tree(index, mark, ledger->epoch_levels, ledger->epoch_pages,
											check->epochs, NULL);
	return sift_derived_read_epochs(index, mark, check->epochs, NULL);
}

typedef struct EpochWrite
{
	const SiftDerivedEpoch *items;
	uint64		gen;
	BlockNumber prev;
	int			n;
	int			reuse;
} EpochWrite;

static void
fill_epoch(char *image, int p, const BlockNumber *blocks, int nblocks, void *arg)
{
	const EpochWrite *w = arg;
	const int	page_idx = w->reuse + p;
	const int	start = page_idx * (int) EPOCH_CAP;
	const int	n = Min((int) EPOCH_CAP, w->n - start);
	EpochPage  *page;

	(void) nblocks;
	sift_page_init_part(image, SIFT_PT_DERIVED_LINK, w->gen, 0);
	page = (EpochPage *) SiftPageGetData(image);
	page->magic = EPOCH_REV_MAGIC;
	page->n = n;
	page->next = p > 0 ? blocks[p - 1] : w->prev;
	memcpy(page->items, w->items + start, n * sizeof(*w->items));
	SiftPageSetUsed(image, offsetof(EpochPage, items) + n * sizeof(*w->items));
	sift_page_seal(image);
}

BlockNumber
sift_derived_write_epochs(Relation index, const SiftDerivedLedger *ledger, const SiftDerivedLedger *old,
						  uint64 gen, SiftUncommittedGuard *guard, BlockNumber *pages, BlockNumber below)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, write_epochs_visits, count));
	const int	count = sift_derived_epoch_pages(ledger->validated.count);
	const int	old_count = old ? sift_derived_epoch_pages(old->validated.count) : 0;
	int			reuse = 0;

	if (old && old->keyed && !old->v4 && old->epochs_rev && BlockNumberIsValid(old->validated.head))
	{
		const int	limit = Min(count, old_count);

		while (reuse < limit)
		{
			const int	start = reuse * EPOCH_CAP;
			const int	n = Min(EPOCH_CAP, ledger->validated.count - start);
			const int	old_n = Min(EPOCH_CAP, old->validated.count - start);
			const int	blk_idx = old->nblocks - old_count + reuse;
			const BlockNumber blk = old->blocks[blk_idx];

			if (n != old_n ||
				(below != InvalidBlockNumber && blk >= below) ||
				memcmp(ledger->epochs + start, old->epochs + start, n * sizeof(SiftDerivedEpoch)))
				break;
			pages[reuse] = blk;
			reuse++;
		}
	}
	if (reuse < count)
	{
		const int	rewrite = count - reuse;
		EpochWrite	w = {ledger->epochs, gen, reuse > 0 ? pages[reuse - 1] : InvalidBlockNumber,
			(int) ledger->validated.count, reuse};

		for (int i = 0; i < rewrite; i++)
			pages[reuse + i] = sift_uncommitted_guard_alloc_meta(guard, index);
		sift_f2_pages_write(index, pages + reuse, rewrite, fill_epoch, &w);
	}
	return count ? pages[count - 1] : InvalidBlockNumber;
}

static bool
epoch_leaf_fits(const SiftDerivedEpoch *epochs, int start, int count)
{
	if (count <= (int) EPOCH_TREE_LEAF_CAP)
		return true;
#ifdef SIFT_HAVE_LZ4
	if (count <= EPOCH_TREE_LZ4_CAP)
	{
		char		cbuf[EPOCH_TREE_PAYLOAD];
		const int	raw = count * (int) sizeof(SiftDerivedEpoch);
		const int	clen = LZ4_compress_default((const char *) (epochs + start), cbuf, raw, (int) sizeof(cbuf));

		return clen > 0 && clen <= (int) EPOCH_TREE_PAYLOAD;
	}
#endif
	return false;
}

static void
epoch_layout_commit(const SiftDerivedEpoch *epochs, int bound, int match, int *end, int *prior, int *leaves)
{
	const int	prev_start = *leaves <= 1 ? 0 : end[*leaves - 2];

	if (*leaves > 0 && epoch_leaf_fits(epochs, prev_start, bound - prev_start))
	{
		end[*leaves - 1] = bound;
		prior[*leaves - 1] = -1;
	}
	else
	{
		prior[*leaves] = match;
		end[(*leaves)++] = bound;
	}
}

static EpochShape
epoch_tree_layout(const SiftDerivedEpoch *epochs, int nitems,
				  const SiftDerivedEpoch *old_epochs, const EpochShape *old_shape)
{
	if (epoch_leaf_fits(epochs, 0, nitems))
	{
		int		   *end = palloc_array(int, 1);
		int		   *prior = palloc_array(int, 1);

		end[0] = nitems;
		prior[0] = (old_shape->levels == 1 && old_shape->count[0] == 1) ? 0 : -1;
		return epoch_shape_of(nitems, 1, end, prior);
	}

	const int	full = Max(1, (nitems + (int) EPOCH_TREE_LEAF_CAP - 1) / (int) EPOCH_TREE_LEAF_CAP);
	const bool	have_old = old_shape->levels > 0 && old_epochs != NULL && old_shape->nitems > 0;
	/* check-memory: allow at most 2x leaf boundaries for fence-preserving CoW layout */
	int		   *end = palloc_array(int, (Size) 2 * full);
	int		   *prior = palloc_array(int, (Size) 2 * full);
	int			leaves = 0;
	int			start = 0;
	int			next = 0;
	int			match = -1;
	SiftDerivedEpoch fence = have_old ? old_epochs[0] : (SiftDerivedEpoch) {0};

	for (int i = 0; i < nitems; i++)
	{
		int			equal = -1;

		if (have_old)
		{
			while (next < old_shape->count[0])
			{
				const int	cmp = sift_derived_epoch_cmp(&epochs[i], &fence);

				if (cmp < 0)
					break;
				if (cmp == 0)
					equal = next;
				if (++next < old_shape->count[0])
					fence = old_epochs[epoch_leaf_start(old_shape, next)];
			}
		}
		if (i > start && (equal >= 0 || !epoch_leaf_fits(epochs, start, i - start + 1)))
		{
			epoch_layout_commit(epochs, i, match, end, prior, &leaves);
			start = i;
		}
		if (start == i)
			match = equal;
	}
	epoch_layout_commit(epochs, nitems, match, end, prior, &leaves);
	return epoch_shape_of(nitems, leaves, end, prior);
}

typedef struct EpochTreeWrite
{
	const SiftDerivedEpoch *items;
	const EpochShape *shape;
	const EpochBranchEntry *seps;
	int			level;
	const int  *ordinals;
	uint64		gen;
} EpochTreeWrite;

static void
fill_epoch_tree_node(char *image, int p, const BlockNumber *blocks, int nblocks, void *arg)
{
	const EpochTreeWrite *w = arg;
	const int	at = w->ordinals[p];
	const int	n = epoch_entry_count(w->shape, w->level, at);
	const Size	esz = w->level == 0 ? sizeof(SiftDerivedEpoch) : sizeof(EpochBranchEntry);
	const Size	bytes = (Size) n * esz;
	EpochTreePage *page;

	(void) blocks;
	(void) nblocks;
	sift_page_init_part(image, SIFT_PT_DERIVED_LINK, w->gen, 0);
	page = (EpochTreePage *) SiftPageGetData(image);
	page->magic = EPOCH_TREE_MAGIC;
	page->level = (uint16) w->level;
	page->n = (uint16) n;
	page->flags = 0;
	page->reserved = 0;
	if (w->level == 0)
	{
		const SiftDerivedEpoch *src = w->items + epoch_leaf_start(w->shape, at);

		if (n > (int) EPOCH_TREE_LEAF_CAP)
		{
#ifdef SIFT_HAVE_LZ4
			const int	clen = LZ4_compress_default((const char *) src, page->entries,
													(int) bytes, (int) EPOCH_TREE_PAYLOAD);

			SIFT_INVARIANT(clen > 0 && clen <= (int) EPOCH_TREE_PAYLOAD,
						   "planned LZ4 EpochTree leaf must fit");
			page->flags = EPOCH_TREE_FLAG_LZ4;
			SiftPageSetUsed(image, EPOCH_TREE_HDR + (Size) clen);
#else
			SIFT_INVARIANT(false, "EpochTree leaf exceeds uncompressed capacity without LZ4");
#endif
		}
		else
		{
			memcpy(page->entries, src, bytes);
			SiftPageSetUsed(image, EPOCH_TREE_HDR + bytes);
		}
	}
	else
	{
		memcpy(page->entries, w->seps + w->shape->offset[w->level - 1] + at * (int) EPOCH_TREE_BRANCH_CAP, bytes);
		SiftPageSetUsed(image, EPOCH_TREE_HDR + bytes);
	}
	sift_page_seal(image);
}

BlockNumber
sift_derived_write_epoch_tree(Relation index, const SiftDerivedLedger *ledger,
							  const SiftDerivedLedger *old, uint64 gen,
							  SiftUncommittedGuard *guard, BlockNumber *pages,
							  BlockNumber below, uint16 *levels_out, uint32 *npages_out)
{
	const int	nitems = (int) ledger->validated.count;

	if (nitems == 0)
	{
		*levels_out = 0;
		*npages_out = 0;
		return InvalidBlockNumber;
	}

	const bool	has_old = old != NULL && old->v4 && old->epoch_levels > 0 &&
		old->epoch_nleaves > 0 && old->epoch_pages > 0 &&
		old->epochs != NULL && old->blocks != NULL;
	const EpochShape old_shape = has_old ?
		epoch_shape_of((int) old->validated.count, old->epoch_nleaves, old->epoch_leaf_end, NULL) :
		(EpochShape) {0};
	const BlockNumber *old_blks = has_old ? old->blocks + (old->nblocks - (int) old->epoch_pages) : NULL;
	const EpochShape shape = epoch_tree_layout(ledger->epochs, nitems, has_old ? old->epochs : NULL, &old_shape);
	/* check-memory: allow one separator entry per EpochTree page */
	EpochBranchEntry *seps = palloc0_array(EpochBranchEntry, shape.npages);

	for (int level = 0; level < shape.levels; level++)
	{
		BlockNumber pending[64];
		int			ordinals[lengthof(pending)];
		int			nwrites = 0;
		EpochTreeWrite w = {
			.items = ledger->epochs,
			.shape = &shape,
			.seps = seps,
			.level = level,
			.ordinals = ordinals,
			.gen = gen
		};

		for (int at = 0; at < shape.count[level]; at++)
		{
			BlockNumber *out = &pages[shape.offset[level] + at];
			const int	n = epoch_entry_count(&shape, level, at);

			if (level == 0)
			{
				const int	start = epoch_leaf_start(&shape, at);
				const int	was = shape.prior != NULL ? shape.prior[at] : at;

				if (has_old && was >= 0 && was < old_shape.count[0] &&
					n == epoch_entry_count(&old_shape, 0, was))
				{
					const int	old_slot = old_shape.offset[0] + was;
					const BlockNumber ob = old_blks[old_slot];
					const int	old_start = epoch_leaf_start(&old_shape, was);

					if ((below == InvalidBlockNumber || ob < below) &&
						memcmp(ledger->epochs + start, old->epochs + old_start,
							   (Size) n * sizeof(SiftDerivedEpoch)) == 0)
					{
						*out = ob;
						seps[shape.offset[0] + at] = (EpochBranchEntry) {
							.max_src_gen = ledger->epochs[start + n - 1].src_gen,
							.child_blk = ob,
							.subtree_count = (uint32) n
						};
						continue;
					}
				}
				*out = pending[nwrites] = sift_uncommitted_guard_alloc_meta(guard, index);
				seps[shape.offset[0] + at] = (EpochBranchEntry) {
					.max_src_gen = ledger->epochs[start + n - 1].src_gen,
					.child_blk = *out,
					.subtree_count = (uint32) n
				};
			}
			else
			{
				const EpochBranchEntry *children = seps + shape.offset[level - 1] + at * (int) EPOCH_TREE_BRANCH_CAP;
				uint64		total = 0;

				for (int i = 0; i < n; i++)
					total += children[i].subtree_count;
				if (has_old && level < old_shape.levels && at < old_shape.count[level] &&
					n == epoch_entry_count(&old_shape, level, at))
				{
					const int	old_slot = old_shape.offset[level] + at;
					const BlockNumber ob = old_blks[old_slot];
					const BlockNumber *cur_ch = pages + shape.offset[level - 1] + at * (int) EPOCH_TREE_BRANCH_CAP;
					const BlockNumber *old_ch = old_blks + old_shape.offset[level - 1] + at * (int) EPOCH_TREE_BRANCH_CAP;

					if ((below == InvalidBlockNumber || ob < below) &&
						memcmp(cur_ch, old_ch, (Size) n * sizeof(BlockNumber)) == 0)
					{
						*out = ob;
						seps[shape.offset[level] + at] = (EpochBranchEntry) {
							.max_src_gen = children[n - 1].max_src_gen,
							.child_blk = ob,
							.subtree_count = (uint32) total
						};
						continue;
					}
				}
				*out = pending[nwrites] = sift_uncommitted_guard_alloc_meta(guard, index);
				seps[shape.offset[level] + at] = (EpochBranchEntry) {
					.max_src_gen = children[n - 1].max_src_gen,
					.child_blk = *out,
					.subtree_count = (uint32) total
				};
			}
			ordinals[nwrites++] = at;
			if (nwrites == (int) lengthof(pending))
				sift_derived_flush_pages(index, pending, &nwrites, fill_epoch_tree_node, &w);
		}
		sift_derived_flush_pages(index, pending, &nwrites, fill_epoch_tree_node, &w);
	}
	pfree(seps);
	if (shape.end != NULL)
		pfree(shape.end);
	if (shape.prior != NULL)
		pfree(shape.prior);
	*levels_out = (uint16) shape.levels;
	*npages_out = (uint32) shape.npages;
	return pages[shape.npages - 1];
}
