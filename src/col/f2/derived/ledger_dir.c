#include "postgres.h"
#include "core/bounds.h"

#include "agg/order/bsort.h"
#include "col/f2/derived/ledger_dir.h"
#include "core/f2/chain_io.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/spool.h"

#ifdef SIFT_TESTING
#include "core/sql/sql.h"

static uint64 pages_read;
static uint64 records_read;

PG_FUNCTION_INFO_V1(sift_test_ledger_work);
Datum
sift_test_ledger_work(PG_FUNCTION_ARGS)
{
	Datum values[] = {Int64GetDatum(pages_read), Int64GetDatum(records_read)};
	bool nulls[lengthof(values)] = {0};

	pages_read = records_read = 0;
	return sift_result_row(fcinfo, values, nulls);
}
#endif

#define GRANULE_DIR_MAGIC UINT32_C(0x50474431)
#define KEYED_LINK_MODE 0x80
#define HAS_DV_LINK_MODE 0x40
#define RESUME_LINK_MODE 0x20
#define HAS_LOOKUP_CERT_MODE 0x10
StaticAssertDecl((HAS_LOOKUP_CERT_MODE & (KEYED_LINK_MODE | HAS_DV_LINK_MODE | RESUME_LINK_MODE)) == 0,
				 "lookup certification requires a distinct directory flag");
#define EPOCH_MAGIC UINT32_C(0x50474531)
#define KEYED_DIR_MAGIC UINT32_C(0x50474432)
#define GRANULE_DIR_LEVELS 4
#define LOOKUP_CERT_BYTES (2 * sizeof(SiftConnStamp))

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
#define CERT_ROOT_LEAF_CAP ((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(SiftDerivedWatermark) - LOOKUP_CERT_BYTES) / sizeof(SiftDerivedRecord))
#define BRANCH_CAP ((SIFT_PAGE_PAYLOAD - DIR_HEADER) / sizeof(BlockNumber))
#define KEYED_BRANCH_CAP ((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(SiftDerivedWatermark)) / sizeof(BlockNumber))
#define CERT_BRANCH_CAP ((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(SiftDerivedWatermark) - LOOKUP_CERT_BYTES) / sizeof(BlockNumber))
StaticAssertDecl(DIR_HEADER + LEAF_CAP * sizeof(SiftDerivedRecord) + sizeof(SiftDerivedWatermark) <= SIFT_PAGE_PAYLOAD,
				 "the validation watermark fits the directory root");
StaticAssertDecl(sizeof(SiftDerivedResumeCursor) == sizeof(SiftDerivedWatermark),
				 "the resume cursor fits the validation watermark slot");
StaticAssertDecl(DIR_HEADER + CERT_ROOT_LEAF_CAP * sizeof(SiftDerivedRecord) + sizeof(SiftDerivedWatermark) + LOOKUP_CERT_BYTES <= SIFT_PAGE_PAYLOAD,
				 "the validation watermark and lookup certification fit a certified directory root");

typedef struct EpochPage
{
	uint32 magic;
	uint32 n;
	uint32 crc32c;
	BlockNumber next;
	SiftDerivedEpoch items[FLEXIBLE_ARRAY_MEMBER];
} EpochPage;

#define EPOCH_CAP ((SIFT_PAGE_PAYLOAD - offsetof(EpochPage, items)) / sizeof(SiftDerivedEpoch))

static int
epoch_pages(uint32 n)
{
	return (n + EPOCH_CAP - 1) / EPOCH_CAP;
}

static Size
inline_epochs(const SiftDerivedWatermark *mark)
{
	return BlockNumberIsValid(mark->head) ? 0 : mark->count * sizeof(SiftDerivedEpoch);
}

static bool
read_epochs(Relation index, const SiftDerivedWatermark *mark, const SiftDerivedEpoch *check, SiftDerivedLedger *ledger)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, read_epochs_visits, count));
	BlockNumber blk = mark->head;
	bool same = true;

	for (uint32 at = 0; at < mark->count; at += EPOCH_CAP)
	{
		PGAlignedBlock image;
		Buffer buf = sift_blk_read(index, blk, BUFFER_LOCK_SHARE);
		const EpochPage *page = (const EpochPage *) SiftPageGetData(image.data);
		const uint32 n = Min(mark->count - at, EPOCH_CAP);
		const Size bytes = n * sizeof(SiftDerivedEpoch);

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
	return read_epochs(index, mark, check->epochs, NULL);
}

typedef struct EpochWrite
{
	const SiftDerivedEpoch *items;
	uint64 gen;
	BlockNumber next;
	int n;
} EpochWrite;

static void
fill_epoch(char *image, int p, const BlockNumber *blocks, int nblocks, void *arg)
{
	const EpochWrite *w = arg;
	EpochPage *page;

	sift_page_init_part(image, SIFT_PT_DERIVED_LINK, w->gen, 0);
	page = (EpochPage *) SiftPageGetData(image);
	page->magic = EPOCH_MAGIC;
	page->n = w->n;
	page->next = w->next;
	memcpy(page->items, w->items, w->n * sizeof(*w->items));
	SiftPageSetUsed(image, offsetof(EpochPage, items) + w->n * sizeof(*w->items));
	sift_page_seal(image);
}

static BlockNumber
write_epochs(Relation index, const SiftDerivedLedger *ledger, const SiftDerivedLedger *old,
			 uint64 gen, SiftUncommittedGuard *guard, BlockNumber *pages)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, write_epochs_visits, count));
	const int count = epoch_pages(ledger->validated.count);
	int rewrite = count;

	if (old && old->keyed && BlockNumberIsValid(old->validated.head) && old->validated.count == ledger->validated.count)
	{
		while (rewrite > 0)
		{
			const int start = (rewrite - 1) * EPOCH_CAP;
			const int n = Min(EPOCH_CAP, ledger->validated.count - start);

			if (memcmp(ledger->epochs + start, old->epochs + start, n * sizeof(SiftDerivedEpoch)))
				break;
			rewrite--;
			pages[rewrite] = old->blocks[old->nblocks - count + rewrite];
		}
	}
	for (int i = rewrite - 1; i >= 0; i--)
	{
		const int start = i * EPOCH_CAP;
		EpochWrite w = {ledger->epochs + start, gen, i + 1 < count ? pages[i + 1] : InvalidBlockNumber,
			Min(EPOCH_CAP, ledger->validated.count - start)};

		pages[i] = sift_uncommitted_guard_alloc_meta(guard, index);
		sift_f2_pages_write(index, pages + i, 1, fill_epoch, &w);
	}
	return count ? pages[0] : InvalidBlockNumber;
}

typedef struct DirShape
{
	int nrecords;
	int fan;
	bool keyed;
	int *end;
	int *prior;
	int levels;
	int npages;
	int count[GRANULE_DIR_LEVELS];
	int offset[GRANULE_DIR_LEVELS];
} DirShape;

static DirShape
shape_of(int n, int leaves, int *end, bool keyed, bool certified)
{
	DirShape shape = {.nrecords = n,.keyed = keyed,.fan = certified ? CERT_BRANCH_CAP : keyed ? KEYED_BRANCH_CAP : BRANCH_CAP,.levels = 1,.count = {leaves},.end = end};

	for (int k = 0;; k++)
	{
		shape.offset[k] = shape.npages;
		shape.npages += shape.count[k];
		if (shape.count[k] == 1)
			return shape;
		SIFT_INVARIANT(k + 1 < GRANULE_DIR_LEVELS, "granule directory levels fit the record limit");
		shape.count[k + 1] = (shape.count[k] + shape.fan - 1) / shape.fan;
		shape.levels++;
	}
}

static int
leaf_start(const DirShape *shape, int at)
{
	return shape->end == NULL ? at * LEAF_CAP : at == 0 ? 0 : shape->end[at - 1];
}

static int
entry_count(const DirShape *shape, int level, int at)
{
	if (level == 0 && shape->end != NULL)
		return shape->end[at] - leaf_start(shape, at);
	return level == 0 ? Min(LEAF_CAP, shape->nrecords - at * LEAF_CAP) :
		Min(shape->fan, shape->count[level - 1] - at * shape->fan);
}

typedef struct LeafFence
{
	int ordinal;
	uint64 first;
	uint32 start;
	uint64 gen;
	uint64 end;
} LeafFence;

struct SiftDerivedCursor
{
	Relation index;
	uint64 generation;
	DirShape shape;
	bool packed;
	int ordinal[GRANULE_DIR_LEVELS];
	BlockNumber branch[GRANULE_DIR_LEVELS - 1][BRANCH_CAP];
	LeafFence fence[64];
	uint64 wanted;
	uint32 granule;
	SiftDerivedRecord leaf[LEAF_CAP];
	int count;
	SiftDerivedRecord result[2];
};

static void
check_record(Relation index, const SiftDerivedLedger *ledger, const SiftDerivedRecord *r, const SiftDerivedRecord *prev, bool packed, bool continuation)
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
		span == 0 || (!continuation && r->granule != granule) || (uint64) r->granule + span > PG_UINT32_MAX ||
		(prev != NULL && sift_derived_record_cmp(ledger, prev, r) >= 0))
		SIFT_CORRUPT(index, "An invalid record is in the preaggregate granule directory.");
}

static uint64
record_end(const SiftDerivedLedger *ledger, const SiftDerivedRecord *r)
{
	return ledger->header.link_mode == SIFT_DERIVED_GRANULE_LINKS ?
		(uint64) r->granule + sift_derived_granule_span(r) : 1;
}

static int
fence_compare(const LeafFence *f, uint64 gen, uint32 granule)
{
	if (gen < f->first || (gen == f->first && granule < f->start))
		return -1;
	if (gen > f->gen || (gen == f->gen && granule >= f->end))
		return 1;
	return 0;
}

static void
probe_leaf(SiftDerivedCursor *cursor, const SiftDerivedLedger *ledger, int at, const SiftDerivedRecord *records, int n)
{
	sift_phase_visit(sift_resource_id(col_derived_seek, probe_leaf_visits, count));
	if (!n)
		return;
	LeafFence *f = &cursor->fence[at % lengthof(cursor->fence)];
	const SiftDerivedRecord *last = &records[n - 1];

	for (int i = 0; i < n; i++)
		check_record(cursor->index, ledger, records + i, i ? records + i - 1 : NULL, cursor->packed, !i && at > 0);
	*f = (LeafFence) {at + 1, records->link.src_gen, records->granule, last->link.src_gen, record_end(ledger, last)};
	if (cursor->shape.levels > 1 && fence_compare(f, cursor->wanted, cursor->granule))
		return;
	cursor->ordinal[0] = at;
	cursor->count = n;
	memcpy(cursor->leaf, records, n * sizeof(*records));
#ifdef SIFT_TESTING
	records_read += n;
#endif
}

static void
read_node(Relation index, BlockNumber blk, uint64 gen, DirShape *shape, SiftDerivedLedger *ledger,
		  int level, int at, bool header_only, SiftDerivedRecord *first, SiftDerivedCursor *cursor)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, read_node_visits, count));
	PGAlignedBlock image;
	const bool root = level < 0;
#ifdef SIFT_TESTING
	pages_read++;
#endif
	Buffer buf = sift_blk_read(index, blk, BUFFER_LOCK_SHARE);
	const GranuleDirPage *page = (const GranuleDirPage *) SiftPageGetData(image.data);

	memcpy(image.data, BufferGetPage(buf), BLCKSZ);
	UnlockReleaseBuffer(buf);
	sift_page_expect(index, image.data, blk, SIFT_PT_DERIVED_LINK, root ? gen : 0, 0);
	const bool keyed = page->magic == KEYED_DIR_MAGIC;
	const int n = page->n;

	if (!sift_page_sum_ok(image.data) || (!keyed && page->magic != GRANULE_DIR_MAGIC) || (!root && keyed != shape->keyed))
		SIFT_CORRUPT(index, "Block %u has an invalid derived directory checksum or magic.", blk);
	if (root)
	{
		const int count = shape->nrecords;
		const uint8 mode = keyed ? page->root.link_mode & ~(KEYED_LINK_MODE | HAS_DV_LINK_MODE | RESUME_LINK_MODE | HAS_LOOKUP_CERT_MODE) : page->root.link_mode;
		const uint32 leaves = keyed ? page->ordinal : Max(1, (count + LEAF_CAP - 1) / LEAF_CAP);

		if (!leaves || leaves > 2 * Max(1, (count + LEAF_CAP - 1) / LEAF_CAP) || leaves * LEAF_CAP < count ||
			mode < SIFT_DERIVED_PART_1TO1 || mode > SIFT_DERIVED_GRANULE_LINKS ||
			keyed != ((page->root.link_mode & KEYED_LINK_MODE) != 0) ||
			page->root.derived_state < SIFT_DERIVED_BUILDING || page->root.derived_state > SIFT_DERIVED_STALE)
			SIFT_CORRUPT(index, "Block %u has an invalid derived directory root.", blk);
		*shape = shape_of(count, leaves, NULL, keyed, keyed && (page->root.link_mode & HAS_LOOKUP_CERT_MODE));
		level = shape->levels - 1;
		ledger->header = page->root;
		ledger->header.link_mode = mode;
		ledger->keyed = keyed;
		if (keyed)
		{
			ledger->has_dv = (page->root.link_mode & HAS_DV_LINK_MODE) != 0;
			if (page->root.link_mode & RESUME_LINK_MODE)
			{
				memcpy(&ledger->resume, page->entries, sizeof(ledger->resume));
				ledger->validated = (SiftDerivedWatermark) {0};
				if (!ledger->resume.src_gen)
					SIFT_CORRUPT(index, "Block %u has an invalid derived resume cursor.", blk);
			}
			else
			{
				ledger->resume = (SiftDerivedResumeCursor) {0};
				memcpy(&ledger->validated, page->entries, sizeof(ledger->validated));
				if (ledger->validated.count > count ||
					(!ledger->validated.count && BlockNumberIsValid(ledger->validated.head)))
					SIFT_CORRUPT(index, "Block %u has an invalid derived validation watermark.", blk);
			}
			ledger->lookup_certified = (page->root.link_mode & HAS_LOOKUP_CERT_MODE) != 0;
			if (ledger->lookup_certified)
				memcpy(ledger->certified_lookup, page->entries + sizeof(ledger->validated), LOOKUP_CERT_BYTES);
		}
		if (!header_only)
		{
			ledger->blocks = palloc_array(BlockNumber, shape->npages + epoch_pages(ledger->validated.count));
			ledger->nblocks = shape->npages;
			ledger->leaf_end = palloc_array(int, leaves);
			ledger->nleaves = leaves;
		}
	}
	const Size extra = keyed && root ? sizeof(SiftDerivedWatermark) + (ledger->lookup_certified ? LOOKUP_CERT_BYTES : 0) : 0;
	const Size stamps = extra ? inline_epochs(&ledger->validated) : 0;
	const char *entries = page->entries + extra;
	const Size bytes = n * (level == 0 ? sizeof(SiftDerivedRecord) : sizeof(BlockNumber));

	if (page->level != level || SiftPageGetUsed(image.data) != DIR_HEADER + extra + bytes + stamps ||
		DIR_HEADER + extra + bytes + stamps > SIFT_PAGE_PAYLOAD ||
		((!keyed || (!root && level > 0)) && page->ordinal != at) ||
		(!keyed && n != entry_count(shape, level, at)) ||
		(level == 0 ? (n > LEAF_CAP || (!n && shape->nrecords) || n > shape->nrecords - ledger->n) :
		 n != entry_count(shape, level, at)))
		SIFT_CORRUPT(index, "Block %u has an invalid derived directory page.", blk);
	if (level == 0 && keyed && !root && page->ordinal != (uint32) ((const SiftDerivedRecord *) entries)->link.src_gen)
		SIFT_CORRUPT(index, "Block %u has an invalid derived directory generation.", blk);
	if (cursor != NULL)
	{
		if (level > 0)
		{
			cursor->ordinal[level] = at;
			memcpy(cursor->branch[level - 1], entries, bytes);
		}
		else
			probe_leaf(cursor, ledger, at, (const SiftDerivedRecord *) entries, n);
		return;
	}
	if (stamps)
	{
		ledger->epochs = palloc(stamps);
		memcpy(ledger->epochs, entries + bytes, stamps);
	}
	if (header_only && first == NULL)
		return;
	if (!header_only)
		ledger->blocks[shape->offset[level] + at] = blk;
	if (level == 0)
	{
		if (ledger->input != NULL)
			sift_spool_write(ledger->input, entries, bytes);
		else if (!header_only)
			memcpy(ledger->records + ledger->n, entries, bytes);
		else if (n != 0)
			memcpy(first, entries, sizeof(*first));
		if (!header_only)
		{
#ifdef SIFT_TESTING
			records_read += n;
#endif
			ledger->n += n;
			ledger->leaf_end[at] = ledger->n;
		}
	}
	else
		for (int i = 0; i < (header_only ? 1 : n); i++)
		{
			BlockNumber child;

			memcpy(&child, entries + i * sizeof(child), sizeof(child));
			read_node(index, child, gen, shape, ledger, level - 1, at * shape->fan + i, header_only, first, NULL);
		}
}

SiftDerivedCursor *
sift_derived_cursor_open(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger)
{
	sift_phase_visit(sift_resource_id(col_derived_seek, derived_cursor_open_visits, count));
	SiftDerivedCursor *cursor = palloc0_object(SiftDerivedCursor);

	*ledger = (SiftDerivedLedger) {0};
	cursor->index = index;
	cursor->generation = meta->derived_link_gen;
	cursor->packed = (meta->common.compat_flags & SIFT_F21_PREAGG_GRANULE_RANGES) != 0;
	if (meta->nderived_links > MaxAllocSize / sizeof(SiftDerivedRecord))
		SIFT_CORRUPT(index, "The preaggregate granule directory has too many records.");
	cursor->shape.nrecords = meta->nderived_links;
	memset(cursor->ordinal, -1, sizeof(cursor->ordinal));
	read_node(index, meta->derived_link_blk, cursor->generation, &cursor->shape, ledger, -1, 0, true, NULL, cursor);
	return cursor;
}

static void
seek_node(SiftDerivedCursor *cursor, const SiftDerivedLedger *ledger, int level, int at)
{
	DirShape *shape = &cursor->shape;
	SiftDerivedLedger page = {.header = ledger->header};

	if (cursor->ordinal[level] == at && (level || cursor->fence[at % lengthof(cursor->fence)].ordinal == at + 1))
		return;
	seek_node(cursor, ledger, level + 1, at / shape->fan);
	read_node(cursor->index, cursor->branch[level][at % shape->fan], cursor->generation,
			  shape, &page, level, at, true, NULL, cursor);
}

const SiftDerivedRecord *
sift_derived_cursor_find(SiftDerivedCursor *cursor, const SiftDerivedLedger *ledger, uint64 gen, uint32 granule, bool baseline)
{
	sift_phase_visit(sift_resource_id(col_derived_seek, derived_cursor_find_visits, count));
	int lo = 0;
	int hi = cursor->shape.count[0];
	SiftDerivedRecord *result = &cursor->result[baseline];

	if (!cursor->shape.nrecords)
		return NULL;
	if (ledger->header.link_mode != SIFT_DERIVED_GRANULE_LINKS)
		granule = 0;
	if (result->link.src_gen == gen && result->granule <= granule && record_end(ledger, result) > granule)
		return result;
	cursor->wanted = gen;
	cursor->granule = granule;
	while (lo < hi)
	{
		int at = lo + (hi - lo) / 2;
		LeafFence *f = &cursor->fence[at % lengthof(cursor->fence)];

		if (f->ordinal != at + 1)
			seek_node(cursor, ledger, 0, at);
		int cmp = fence_compare(f, gen, granule);

		if (!cmp)
		{
			seek_node(cursor, ledger, 0, at);
			break;
		}
		if (cmp > 0)
			lo = at + 1;
		else
			hi = at;
	}
	if (lo == hi)
		return NULL;
	for (int i = 0; i < cursor->count; i++)
	{
		const SiftDerivedRecord *r = &cursor->leaf[i];

		if (r->link.src_gen == gen && r->granule <= granule && record_end(ledger, r) > granule)
		{
			*result = *r;
			return result;
		}
	}
	return NULL;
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
	shape.nrecords = n;
	if (!header_only)
	{
		/* check-memory: allow the records and directory pages named by the anchor */
		ledger->directory = true;
		if (ledger->input == NULL)
			ledger->records = palloc_array(SiftDerivedRecord, Max(n, 1));
	}
	read_node(index, meta->derived_link_blk, meta->derived_link_gen, &shape, ledger, -1, 0, header_only, first, NULL);
	if (header_only)
	{
		if (first != NULL && n > 0)
			check_record(index, ledger, first, NULL, packed, false);
		return;
	}
	if (ledger->validated.count && !ledger->epochs)
	{
		ledger->epochs = palloc_array(SiftDerivedEpoch, ledger->validated.count);
		read_epochs(index, &ledger->validated, NULL, ledger);
	}
	SiftDerivedRecord pair[2];

	if (ledger->n != n)
		SIFT_CORRUPT(index, "The derived directory record count disagrees with its anchor.");
	if (ledger->input != NULL)
		sift_spool_rewind(ledger->input);
	for (uint32 i = 0; i < n; i++)
		check_record(index, ledger, sift_derived_get(ledger, i, &pair[i % 2]), i ? &pair[1 - i % 2] : NULL, packed, false);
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
	SiftDerivedWatermark validated;
	uint64 gen;
} DirWrite;

static const void *
node_items(const SiftDerivedLedger *ledger, const DirShape *shape, const BlockNumber *blocks, int level, int at)
{
	return level == 0 ? (const void *) (ledger->records + leaf_start(shape, at)) :
		(const void *) (blocks + shape->offset[level - 1] + at * shape->fan);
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
	page->magic = w->shape->keyed ? KEYED_DIR_MAGIC : GRANULE_DIR_MAGIC;
	page->level = w->level;
	page->n = n;
	page->ordinal = at;
	const Size cert = w->shape->keyed && w->level == w->shape->levels - 1 && w->ledger->lookup_certified ? LOOKUP_CERT_BYTES : 0;
	const Size extra = w->shape->keyed && w->level == w->shape->levels - 1 ? sizeof(SiftDerivedWatermark) + cert : 0;
	char *entries = page->entries + extra;

	if (w->level == w->shape->levels - 1)
	{
		page->root = w->ledger->header;
		if (extra)
		{
			page->root.link_mode |= KEYED_LINK_MODE | (w->ledger->has_dv ? HAS_DV_LINK_MODE : 0) |
				(w->ledger->lookup_certified ? HAS_LOOKUP_CERT_MODE : 0);
			if (w->ledger->resume.src_gen != 0)
			{
				page->root.link_mode |= RESUME_LINK_MODE;
				memcpy(page->entries, &w->ledger->resume, sizeof(w->ledger->resume));
			}
			else
				memcpy(page->entries, &w->validated, sizeof(w->validated));
			if (w->ledger->lookup_certified)
				memcpy(page->entries + sizeof(w->validated), w->ledger->certified_lookup, LOOKUP_CERT_BYTES);
		}
	}
	if (w->leaf != NULL)
		memcpy(entries, w->leaf, bytes);
	else if (w->level == 0 && w->ledger->output != NULL)
		for (int i = 0; i < n; i++)
		{
			const uint8 *record;
			uint32 len;
			const bool found = sift_bsort_next_raw(w->ledger->output->sort, &record, &len);

			SIFT_INVARIANT(found && len == sizeof(SiftDerivedRecord),
						   "read a sorted granule directory record");
			memcpy(entries + i * len, record, len);
		}
	else if (n != 0)
		memcpy(entries, node_items(w->ledger, w->shape, w->blocks, w->level, at), bytes);
	if (extra)
		page->ordinal = w->shape->count[0];
	else if (w->shape->keyed && w->level == 0)
		page->ordinal = (uint32) ((const SiftDerivedRecord *) entries)->link.src_gen;
	const Size stamps = extra ? inline_epochs(&w->validated) : 0;

	if (stamps)
		memcpy(entries + bytes, w->ledger->epochs, stamps);
	SiftPageSetUsed(image, DIR_HEADER + extra + bytes + stamps);
	sift_page_seal(image);
}

/* Keep the old lower fences. Coalescing adjacent leaves that fit bounds the page count even after deletes. */
static DirShape
layout(const SiftDerivedLedger *ledger, const SiftDerivedLedger *previous, const DirShape *old)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, layout_visits, count));
	const int full = Max(1, (ledger->n + LEAF_CAP - 1) / LEAF_CAP);
	const int min_leaves = ledger->lookup_certified && ledger->n > (int) CERT_ROOT_LEAF_CAP ? Max(2, full) : full;
	int *end;
	int *prior;
	int leaves = 0;
	int start = 0;
	int next = 0;
	int match = -1;
	SiftDerivedRecord fence;

#ifdef SIFT_TESTING
	if (ledger->legacy)
		return shape_of(ledger->n, full, NULL, false, false);
#endif
	if (min_leaves == 1 || !old->levels || !previous->n)
	{
		if (min_leaves == 2 && full == 1)
		{
			end = palloc_array(int, 2);
			end[0] = (int) CERT_ROOT_LEAF_CAP;
			end[1] = ledger->n;
			return shape_of(ledger->n, 2, end, true, ledger->lookup_certified);
		}
		return shape_of(ledger->n, min_leaves, NULL, true, ledger->lookup_certified);
	}
	end = palloc_array(int, (Size) 2 * full);
	prior = palloc_array(int, (Size) 2 * full);
	sift_derived_get(previous, 0, &fence);
	for (int i = 0; i < ledger->n; i++)
	{
		SiftDerivedRecord item;
		int equal = -1;

		sift_derived_get(ledger, i, &item);
		while (next < old->count[0] && sift_derived_record_cmp(ledger, &item, &fence) >= 0)
		{
			if (sift_derived_record_cmp(ledger, &item, &fence) == 0)
				equal = next;
			if (++next < old->count[0])
				sift_derived_get(previous, leaf_start(old, next), &fence);
		}
		if (i > start && (equal >= 0 || i - start == LEAF_CAP))
		{
			if (leaves && i - (leaves == 1 ? 0 : end[leaves - 2]) <= LEAF_CAP)
				leaves--;
			else
				prior[leaves] = match;
			end[leaves++] = i;
			start = i;
		}
		if (start == i)
			match = equal;
	}
	if (leaves && ledger->n - (leaves == 1 ? 0 : end[leaves - 2]) <=
		(leaves == 1 && ledger->lookup_certified ? (int) CERT_ROOT_LEAF_CAP : (int) LEAF_CAP))
		leaves--;
	else
		prior[leaves] = match;
	end[leaves++] = ledger->n;
	DirShape shape = shape_of(ledger->n, leaves, end, true, ledger->lookup_certified);

	shape.prior = prior;
	return shape;
}

BlockNumber
sift_derived_dir_write(Relation index, const SiftDerivedLedger *ledger, const SiftDerivedLedger *previous, uint64 gen,
					   SiftUncommittedGuard *guard, BlockNumber **blocks, int *nblocks)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, derived_dir_write_visits, count));
	const DirShape old = previous != NULL && previous->keyed ?
		shape_of(previous->n, previous->nleaves, previous->leaf_end, true, previous->lookup_certified) : (DirShape) {0};
	const bool validate = old.levels && ledger->input && ledger->input == previous->input &&
		(ledger->lookup_certified == previous->lookup_certified || previous->nleaves <= (int) CERT_BRANCH_CAP) &&
		!(ledger->lookup_certified && old.levels == 1 && ledger->n > (int) CERT_ROOT_LEAF_CAP);
	const DirShape shape = validate ? old : layout(ledger, previous, &old);
	/* check-memory: allow one block reference per directory page */
	BlockNumber *pages = palloc_array(BlockNumber, shape.npages + epoch_pages(ledger->validated.count));
	DirWrite w = {.ledger = ledger,.shape = &shape,.blocks = pages,.gen = gen};

	SiftDerivedRecord *leaf = ledger->output != NULL && ledger->output->records != NULL ?
		palloc_array(SiftDerivedRecord, LEAF_CAP) : NULL;
	SiftDerivedRecord *before = previous != NULL && previous->input != NULL ?
		palloc_array(SiftDerivedRecord, LEAF_CAP) : NULL;

	w.validated = ledger->resume.src_gen != 0 ? (SiftDerivedWatermark) {0} : ledger->validated;
	const int top = shape.levels - 1;
	const Size root_bytes = DIR_HEADER + sizeof(w.validated) +
		(ledger->lookup_certified ? LOOKUP_CERT_BYTES : 0) +
		entry_count(&shape, top, 0) * (top ? sizeof(BlockNumber) : sizeof(SiftDerivedRecord));

	w.validated.head = InvalidBlockNumber;
	if (w.validated.count > 0 && (top > 0 || root_bytes + inline_epochs(&w.validated) > SIFT_PAGE_PAYLOAD))
		w.validated.head = write_epochs(index, ledger, previous, gen, guard, pages + shape.npages);
	if (leaf != NULL)
		sift_spool_rewind(ledger->output->records);
	if (validate)
		memcpy(pages, previous->blocks, (shape.npages - 1) * sizeof(*pages));
	for (int level = validate ? shape.levels - 1 : 0; level < shape.levels; level++)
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
			const int was = level == 0 && shape.prior ? shape.prior[at] : at;

			if (w.leaf != NULL)
				sift_spool_read(ledger->output->records, leaf, bytes);
			if (shape.keyed && level + 1 < Min(shape.levels, old.levels) && was >= 0 && was < old.count[level] &&
				n == entry_count(&old, level, was))
			{
				const void *items = w.leaf != NULL ? w.leaf : node_items(ledger, &shape, pages, level, at);
				const void *prior;

				if (level == 0 && before != NULL)
				{
					sift_spool_seek(previous->input, leaf_start(&old, was) * sizeof(*before));
					sift_spool_read(previous->input, before, bytes);
					prior = before;
				}
				else
					prior = node_items(previous, &old, previous->blocks, level, was);
				if (memcmp(items, prior, bytes) == 0)
				{
#ifdef SIFT_TESTING
					sift_link_reused++;
#endif
					*out = previous->blocks[old.offset[level] + was];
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
	*nblocks = shape.npages + (BlockNumberIsValid(w.validated.head) ? epoch_pages(w.validated.count) : 0);
	return pages[shape.npages - 1];
}
