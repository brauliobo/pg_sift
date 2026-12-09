#include "postgres.h"

#include "access/transam.h"

#include "col/f2/derived/derived.h"
#include "col/f2/part/format.h"
#include "core/f2/chain_io.h"
#include "core/f2/fsm/release_guard.h"
#include "core/page_io.h"
#include "core/shm/manifest.h"

typedef struct SiftDerivedLinkPage
{
	uint32      magic;
	uint16      n;
	uint16      reserved;
	uint32      crc32c;
	BlockNumber next;
	SiftDerivedLinkHeader header;
	SiftDerivedRecord records[FLEXIBLE_ARRAY_MEMBER];
} SiftDerivedLinkPage;

StaticAssertDecl(offsetof(SiftDerivedLinkPage, crc32c) == SIFT_PAGE_CRC_OFF, "derived ledger CRC offset");

#define LINK_HEADER_SIZE offsetof(SiftDerivedLinkPage, records)
#define LINK_CAP ((SIFT_PAGE_PAYLOAD - LINK_HEADER_SIZE) / sizeof(SiftDerivedRecord))

static const SiftDerivedLinkPage *
check_header(Relation rel, Page page, BlockNumber blk)
{
	const SiftDerivedLinkPage *p = (const SiftDerivedLinkPage *) SiftPageGetData(page);

	if (SiftPageGetUsed(page) < LINK_HEADER_SIZE || p->n > LINK_CAP ||
		SiftPageGetUsed(page) != LINK_HEADER_SIZE + p->n * sizeof(*p->records) ||
		p->header.derived_state < SIFT_DERIVED_BUILDING || p->header.derived_state > SIFT_DERIVED_STALE ||
		p->header.link_mode < SIFT_DERIVED_PART_1TO1 || p->header.link_mode > SIFT_DERIVED_MULTI_GEN)
		SIFT_CORRUPT(rel, "Block %u has an invalid derived link page header.", blk);
	return p;
}

typedef struct LedgerRead
{
	SiftDerivedLedger *ledger;
	uint32      count;
} LedgerRead;

static BlockNumber
read_page(Relation index, BlockNumber blk, Page page, void *arg)
{
	LedgerRead *r = arg;
	SiftDerivedLedger *l = r->ledger;
	const SiftDerivedLinkPage *p = check_header(index, page, blk);

	if (l->nblocks == 0)
		l->header = p->header;
	if (l->nblocks >= Max(1, (r->count + LINK_CAP - 1) / LINK_CAP) || l->n + p->n > r->count ||
		(p->next != InvalidBlockNumber && p->n != LINK_CAP) || memcmp(&p->header, &l->header, sizeof(p->header)) != 0)
		SIFT_CORRUPT(index, "Block %u does not agree with the derived link ledger.", blk);
	for (int i = 0; i < p->n; i++)
	{
		const SiftDerivedRecord *d = &p->records[i];
		const SiftDerivedLinkEntry *prev = l->n > 0 ? &l->records[l->n - 1].link : NULL;

		if (d->link.src_gen == 0 || d->link.derived_gen != d->part.part_gen ||
			(prev != NULL && (prev->src_gen > d->link.src_gen || (prev->src_gen == d->link.src_gen &&
			 (prev->derived_gen == 0 || prev->derived_gen >= d->link.derived_gen || l->header.link_mode == SIFT_DERIVED_PART_1TO1)))))
			SIFT_CORRUPT(index, "Block %u holds an invalid or unordered derived link.", blk);
		l->records[l->n++] = *d;
	}
	l->blocks[l->nblocks++] = blk;
	return p->next;
}

void
sift_derived_ledger_read(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger, bool header_only)
{
	uint32      n = meta->nderived_links;
	BlockNumber blk = meta->derived_link_blk;
	uint64      gen = meta->derived_link_gen;
	LedgerRead  read = {ledger, n};

	*ledger = (SiftDerivedLedger) {0};
	if (blk == InvalidBlockNumber)
		return;
	if (header_only)
	{
		Buffer      buf = sift_blk_read(index, blk, BUFFER_LOCK_SHARE);
		Page        page = BufferGetPage(buf);

		sift_page_expect(index, page, blk, SIFT_PT_DERIVED_LINK, gen, 0);
		if (!sift_page_sum_ok(page) || *(const uint32 *) SiftPageGetData(page) != SIFT_DERIVED_LINK_MAGIC)
			SIFT_CORRUPT(index, "Block %u has an invalid derived link page checksum or magic.", blk);
		ledger->header = check_header(index, page, blk)->header;
		UnlockReleaseBuffer(buf);
		return;
	}
	if (n > MaxAllocSize / sizeof(*ledger->records))
		SIFT_CORRUPT(index, "The derived link ledger has too many entries (%u).", n);
	/* check-memory: allow the link ledger by the size in its on-disk anchor */
	ledger->records = palloc_array(SiftDerivedRecord, Max(n, 1));
	ledger->blocks = palloc_array(BlockNumber, Max(1, (n + LINK_CAP - 1) / LINK_CAP));
	sift_f2_chain_read(index, blk, &(SiftChainReadSpec) {
		.what = "the derived link ledger",.type = SIFT_PT_DERIVED_LINK,.magic = SIFT_DERIVED_LINK_MAGIC,
		.gen = gen,.on_page = read_page,.arg = &read
	});
	if (ledger->n != n)
		SIFT_CORRUPT(index, "The derived link ledger holds %d entries, the metapage says %u.", ledger->n, n);
}

const SiftDerivedRecord *
sift_derived_record(const SiftDerivedLedger *ledger, uint64 src_gen)
{
	int         lo = 0;
	int         hi = ledger->n;

	while (lo < hi)
	{
		int         mid = lo + (hi - lo) / 2;

		if (ledger->records[mid].link.src_gen < src_gen)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo < ledger->n && ledger->records[lo].link.src_gen == src_gen ? &ledger->records[lo] : NULL;
}

typedef struct LedgerWrite
{
	const SiftDerivedLedger *ledger;
	uint64      gen;
	SiftUncommittedGuard *guard;
} LedgerWrite;

static BlockNumber
alloc_page(Relation index, void *arg)
{
	LedgerWrite *w = arg;

	return sift_uncommitted_guard_alloc_meta(w->guard, index);
}

static void
fill_page(char *img, int from, int count, BlockNumber next, void *arg)
{
	const LedgerWrite *w = arg;
	SiftDerivedLinkPage *p;

	sift_page_init_part(img, SIFT_PT_DERIVED_LINK, w->gen, 0);
	p = (SiftDerivedLinkPage *) SiftPageGetData(img);
	p->magic = SIFT_DERIVED_LINK_MAGIC;
	p->n = w->ledger->n == 0 ? 0 : count;
	p->next = next;
	p->header = w->ledger->header;
	if (p->n > 0)
		memcpy(p->records, w->ledger->records + from, p->n * sizeof(*p->records));
	SiftPageSetUsed(img, LINK_HEADER_SIZE + p->n * sizeof(*p->records));
	sift_page_seal(img);
}

static void
retire_records(Relation index, const SiftDerivedLedger *ledger, const SiftDerivedLedger *previous, FullTransactionId horizon)
{
	int         next = 0;

	for (int i = 0; i < previous->n; i++)
	{
		const SiftDerivedRecord *d = &previous->records[i];
		int         n;
		SiftExtent *ext;

		while (next < ledger->n && (ledger->records[next].link.src_gen < d->link.src_gen ||
			   (ledger->records[next].link.src_gen == d->link.src_gen && ledger->records[next].link.derived_gen < d->link.derived_gen)))
			next++;
		if (d->link.derived_gen == 0 || (next < ledger->n && ledger->records[next].link.derived_gen == d->link.derived_gen))
			continue;
		ext = sift_part_blocks(sift_part_open_desc(index, &d->part, sift_derived_part_id(index)), &n);
		sift_fsm_release(index, ext, n, horizon);
		pfree(ext);
	}
	for (int i = 0; i < previous->nblocks; i++)
		sift_fsm_release(index, &(SiftExtent) {previous->blocks[i], 1}, 1, horizon);
}

void
sift_derived_ledger_write(Relation index, const SiftDerivedLedger *ledger, const SiftDerivedLedger *previous, SiftUncommittedGuard *parts)
{
	SiftUncommittedGuard *guard = palloc(sizeof(*guard));
	LedgerWrite w = {ledger, sift_manifest_new_gen(index, 1), guard};

	sift_uncommitted_guard_init(guard, index);
	PG_TRY();
	{
		BlockNumber blk = sift_f2_chain_write(index, &(SiftChainSpec) {Max(ledger->n, 1), LINK_CAP, alloc_page, &w, fill_page, &w});
		Buffer      buf = sift_col_meta_lock(index, BUFFER_LOCK_EXCLUSIVE);
		FullTransactionId horizon = ReadNextFullTransactionId();
		SiftXlog    x = sift_xlog_start(index);
		Page        page = sift_xlog_register(&x, buf, 0);
		SiftColMetaPageData *meta = SIFT_COL_META(page);

		meta->derived_link_blk = blk;
		meta->nderived_links = ledger->n;
		meta->derived_link_gen = w.gen;
		meta->manifest_version++;
		meta->total_rows = ledger->header.total_linked_rows;
		meta->total_bytes = ledger->header.total_derived_bytes;
		sift_meta_seal(page, meta->common.struct_size);
		{
			SiftShmIndexMeta shm_meta = sift_col_meta_shm(index, meta);

			sift_xlog_done(&x);
			(void) sift_shm_manifest_publish(&shm_meta, NULL);
		}
		sift_uncommitted_guard_disarm(guard);
		sift_uncommitted_guard_disarm(parts);
		if (previous != NULL)
			retire_records(index, ledger, previous, horizon);
	}
	PG_CATCH();
	{
		sift_uncommitted_guard_rethrow(guard, !guard->armed);
	}
	PG_END_TRY();
	pfree(guard);
}
