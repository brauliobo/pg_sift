#include "postgres.h"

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

#define EPOCH_CAP ((SIFT_PAGE_PAYLOAD - offsetof(EpochPage, items)) / sizeof(SiftDerivedEpoch))

int
sift_derived_epoch_pages(uint32 n)
{
	return (n + EPOCH_CAP - 1) / EPOCH_CAP;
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

bool
sift_derived_epochs_current(Relation index, const SiftDerivedLedger *ledger, const SiftDerivedLedger *check)
{
	const SiftDerivedWatermark *mark = &ledger->validated;

	if (!mark->version || mark->count != check->validated.count)
		return false;
	if (ledger->epochs)
		return memcmp(ledger->epochs, check->epochs, mark->count * sizeof(*ledger->epochs)) == 0;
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

	if (old && old->keyed && old->epochs_rev && BlockNumberIsValid(old->validated.head))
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
