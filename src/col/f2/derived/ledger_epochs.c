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
	BlockNumber blk = mark->head;
	bool		same = true;

	for (uint32 at = 0; at < mark->count; at += EPOCH_CAP)
	{
		PGAlignedBlock image;
#ifdef SIFT_TESTING
		sift_test_epoch_pages_read++;
#endif
		Buffer		buf = sift_blk_read(index, blk, BUFFER_LOCK_SHARE);
		const EpochPage *page = (const EpochPage *) SiftPageGetData(image.data);
		const uint32 n = Min(mark->count - at, EPOCH_CAP);
		const Size	bytes = n * sizeof(SiftDerivedEpoch);

		memcpy(image.data, BufferGetPage(buf), BLCKSZ);
		UnlockReleaseBuffer(buf);
		sift_page_expect(index, image.data, blk, SIFT_PT_DERIVED_LINK, 0, 0);
		if (!sift_page_sum_ok(image.data) || page->magic != EPOCH_MAGIC || page->n != n ||
			SiftPageGetUsed(image.data) != offsetof(EpochPage, items) + bytes ||
			BlockNumberIsValid(page->next) != (at + n < mark->count))
			SIFT_CORRUPT(index, "Block %u has an invalid derived validation page.", blk);
		if (ledger != NULL)
		{
			ledger->blocks[ledger->nblocks++] = blk;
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
	BlockNumber next;
	int			n;
} EpochWrite;

static void
fill_epoch(char *image, int p, const BlockNumber *blocks, int nblocks, void *arg)
{
	const EpochWrite *w = arg;
	const int	start = p * (int) EPOCH_CAP;
	const int	n = Min((int) EPOCH_CAP, w->n - start);
	EpochPage  *page;

	sift_page_init_part(image, SIFT_PT_DERIVED_LINK, w->gen, 0);
	page = (EpochPage *) SiftPageGetData(image);
	page->magic = EPOCH_MAGIC;
	page->n = n;
	page->next = p + 1 < nblocks ? blocks[p + 1] : w->next;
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
	int			rewrite = count;

	if (old && old->keyed && BlockNumberIsValid(old->validated.head) && old->validated.count == ledger->validated.count)
	{
		while (rewrite > 0)
		{
			const int	start = (rewrite - 1) * EPOCH_CAP;
			const int	n = Min(EPOCH_CAP, ledger->validated.count - start);
			const int	blk_idx = old->nblocks - count + rewrite - 1;
			const BlockNumber blk = old->blocks[blk_idx];

			if ((below != InvalidBlockNumber && blk >= below) ||
				memcmp(ledger->epochs + start, old->epochs + start, n * sizeof(SiftDerivedEpoch)))
				break;
			rewrite--;
			pages[rewrite] = blk;
		}
	}
	if (rewrite > 0)
	{
		EpochWrite	w = {ledger->epochs, gen, rewrite < count ? pages[rewrite] : InvalidBlockNumber,
			(int) ledger->validated.count};

		for (int i = 0; i < rewrite; i++)
			pages[i] = sift_uncommitted_guard_alloc_meta(guard, index);
		sift_f2_pages_write(index, pages, rewrite, fill_epoch, &w);
	}
	return count ? pages[0] : InvalidBlockNumber;
}
