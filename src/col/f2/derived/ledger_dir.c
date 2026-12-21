#include "postgres.h"
#include "core/bounds.h"

#include "agg/order/bsort.h"
#include "col/f2/derived/ledger_dir_int.h"
#include "col/f2/preagg/am.h"
#include "core/f2/chain_io.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/spool.h"

#ifdef SIFT_TESTING
#include "core/sql/sql.h"

static uint64 pages_read;
static uint64 records_read;
uint64		sift_test_full_ledger_walks = 0;
uint64		sift_test_epoch_pages_read = 0;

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
#ifdef SIFT_TESTING
		sift_test_epoch_pages_read++;
#endif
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
	const int start = p * (int) EPOCH_CAP;
	const int n = Min((int) EPOCH_CAP, w->n - start);
	EpochPage *page;

	sift_page_init_part(image, SIFT_PT_DERIVED_LINK, w->gen, 0);
	page = (EpochPage *) SiftPageGetData(image);
	page->magic = EPOCH_MAGIC;
	page->n = n;
	page->next = p + 1 < nblocks ? blocks[p + 1] : w->next;
	memcpy(page->items, w->items + start, n * sizeof(*w->items));
	SiftPageSetUsed(image, offsetof(EpochPage, items) + n * sizeof(*w->items));
	sift_page_seal(image);
}

static BlockNumber
write_epochs(Relation index, const SiftDerivedLedger *ledger, const SiftDerivedLedger *old,
			 uint64 gen, SiftUncommittedGuard *guard, BlockNumber *pages, BlockNumber below)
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
			const int blk_idx = old->nblocks - count + rewrite - 1;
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
		EpochWrite w = {ledger->epochs, gen, rewrite < count ? pages[rewrite] : InvalidBlockNumber,
			(int) ledger->validated.count};

		for (int i = 0; i < rewrite; i++)
			pages[i] = sift_uncommitted_guard_alloc_meta(guard, index);
		sift_f2_pages_write(index, pages, rewrite, fill_epoch, &w);
	}
	return count ? pages[0] : InvalidBlockNumber;
}

static DirShape
shape_of(int n, int leaves, int *end, bool keyed, bool certified, bool v3)
{
	const int	fan = v3 ? (int) V3_BRANCH_CAP :
		certified ? (int) CERT_BRANCH_CAP : keyed ? (int) KEYED_BRANCH_CAP : (int) BRANCH_CAP;
	DirShape shape = {.nrecords = n,.keyed = keyed || v3,.v3 = v3,.fan = fan,.levels = 1,.count = {leaves},.end = end};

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

static void
check_record(Relation index, const SiftDerivedLedger *ledger, const SiftDerivedRecord *r, const SiftDerivedRecord *prev, bool packed, bool slices, bool continuation)
{
	const uint64 granule = prev != NULL && r->link.src_gen == prev->link.src_gen ?
		(uint64) prev->granule + sift_derived_granule_span(prev) : 0;
	const uint32 span = sift_derived_granule_span(r);
	const bool single = (r->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) != 0;
	const bool slice = sift_derived_is_slice(r);
	const uint32 slot_off = sift_derived_slice_offset(r);

	if (ledger->header.link_mode != SIFT_DERIVED_GRANULE_LINKS)
	{
		if (slice || r->payload_slice != 0 ||
			r->link.src_gen == 0 || r->link.derived_gen != r->part.part_gen ||
			(prev != NULL && (sift_derived_record_cmp(ledger, prev, r) >= 0 ||
			 (prev->link.src_gen == r->link.src_gen &&
			  (!prev->link.derived_gen || ledger->header.link_mode == SIFT_DERIVED_PART_1TO1)))))
			SIFT_CORRUPT(index, "An invalid record is in the derived directory.");
		return;
	}
	if (r->link.src_gen == 0 || r->link.derived_gen != r->part.part_gen ||
		(!single && !packed) || (single && r->link.derived_gen != 0 && r->part.ngranules != 1) ||
		(!slice && r->payload_slice != 0) ||
		(slice && (!slices || single || r->link.derived_gen == 0 || r->granule < slot_off ||
				   (uint64) slot_off + span > r->part.ngranules)) ||
		span == 0 || (!continuation && r->granule != granule) || (uint64) r->granule + span > PG_UINT32_MAX ||
		(prev != NULL && sift_derived_record_cmp(ledger, prev, r) >= 0))
		SIFT_CORRUPT(index, "An invalid record is in the preaggregate granule directory.");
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
		check_record(cursor->index, ledger, records + i, i ? records + i - 1 : NULL, cursor->packed, cursor->slices, !i && at > 0);
	*f = (LeafFence) {at + 1, records->link.src_gen, records->granule, last->link.src_gen, sift_derived_record_end(ledger, last)};
	if (!cursor->shape.v3 && cursor->shape.levels > 1 && fence_compare(f, cursor->wanted, cursor->granule))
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
	const bool v3 = page->magic == DERIVED_DIR_V3_MAGIC;
	const bool keyed = v3 || page->magic == KEYED_DIR_MAGIC;
	const int n = page->n;

	if (!sift_page_sum_ok(image.data) || (!keyed && page->magic != GRANULE_DIR_MAGIC) ||
		v3 != shape->v3 || (!root && keyed != shape->keyed))
		SIFT_CORRUPT(index, "Block %u has an invalid derived directory checksum or magic.", blk);
	if (root)
	{
		const int count = shape->nrecords;
		uint32 leaves;

		if (v3)
		{
			sift_derived_v3_decode_root(index, blk, page, count, ledger, &leaves);
			*shape = shape_of(count, leaves, NULL, true, ledger->lookup_certified, true);
			level = shape->levels - 1;
		}
		else
		{
			const uint8 mode = keyed ? page->root.link_mode & ~(KEYED_LINK_MODE | HAS_DV_LINK_MODE | RESUME_LINK_MODE | HAS_LOOKUP_CERT_MODE) : page->root.link_mode;

			leaves = keyed ? page->ordinal : Max(1, (count + LEAF_CAP - 1) / LEAF_CAP);
			if (!leaves || leaves > 2 * Max(1, (count + LEAF_CAP - 1) / LEAF_CAP) || leaves * LEAF_CAP < count ||
				mode < SIFT_DERIVED_PART_1TO1 || mode > SIFT_DERIVED_GRANULE_LINKS ||
				keyed != ((page->root.link_mode & KEYED_LINK_MODE) != 0) ||
				page->root.derived_state < SIFT_DERIVED_BUILDING || page->root.derived_state > SIFT_DERIVED_STALE)
				SIFT_CORRUPT(index, "Block %u has an invalid derived directory root.", blk);
			*shape = shape_of(count, leaves, NULL, keyed, keyed && (page->root.link_mode & HAS_LOOKUP_CERT_MODE), false);
			level = shape->levels - 1;
			ledger->header = page->root;
			ledger->header.link_mode = mode;
			ledger->keyed = keyed;
			ledger->root_blk = blk;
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
		}
		if (!header_only)
		{
			ledger->blocks = palloc_array(BlockNumber, shape->npages + epoch_pages(ledger->validated.count));
			ledger->nblocks = shape->npages;
			ledger->leaf_end = palloc_array(int, leaves);
			ledger->nleaves = leaves;
		}
	}
	const Size extra = root ? (v3 ? sizeof(DerivedRootV3) : keyed ? sizeof(SiftDerivedWatermark) + (ledger->lookup_certified ? LOOKUP_CERT_BYTES : 0) : 0) : 0;
	const Size stamps = extra ? inline_epochs(&ledger->validated) : 0;
	const char *entries = page->entries + extra;
	const Size entry_sz = level == 0 ? sizeof(SiftDerivedRecord) : v3 ? sizeof(DerivedBranchEntry) : sizeof(BlockNumber);
	const Size bytes = n * entry_sz;

	if (page->level != level || SiftPageGetUsed(image.data) != DIR_HEADER + extra + bytes + stamps ||
		DIR_HEADER + extra + bytes + stamps > SIFT_PAGE_PAYLOAD ||
		((!keyed || (!root && level > 0)) && page->ordinal != at) ||
		(!keyed && n != entry_count(shape, level, at)) ||
		(level == 0 ? (n > LEAF_CAP || (!n && shape->nrecords) || n > shape->nrecords - ledger->n) :
		 n != entry_count(shape, level, at)))
		SIFT_CORRUPT(index, "Block %u has an invalid derived directory page.", blk);
	if (level > 0 && v3)
		sift_derived_v3_check_branch(index, blk, (const DerivedBranchEntry *) entries, n, root, shape->nrecords);
	if (root && v3 && !ledger->resume.src_gen && ledger->validated.count > (uint32) shape->nrecords &&
		BlockNumberIsValid(ledger->validated.head) && cursor != NULL)
		(void) read_epochs(index, &ledger->validated, NULL, NULL);
	if (level == 0 && keyed && !root && page->ordinal != (uint32) ((const SiftDerivedRecord *) entries)->link.src_gen)
		SIFT_CORRUPT(index, "Block %u has an invalid derived directory generation.", blk);
	if (cursor != NULL)
	{
		if (level > 0)
		{
			cursor->ordinal[level] = at;
			cursor->branch_n[level - 1] = n;
			if (v3)
				memcpy(cursor->branch.v3[level - 1], entries, bytes);
			else
				memcpy(cursor->branch.v2[level - 1], entries, bytes);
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

			if (v3)
				child = ((const DerivedBranchEntry *) entries)[i].child_blk;
			else
				memcpy(&child, entries + i * sizeof(child), sizeof(child));
			read_node(index, child, gen, shape, ledger, level - 1, at * shape->fan + i, header_only, first, NULL);
		}
}

static void
load_v3_child(SiftDerivedCursor *cursor, const SiftDerivedLedger *ledger, BlockNumber blk, int level, int at)
{
	SiftDerivedLedger page = {.header = ledger->header};

	read_node(cursor->index, blk, cursor->generation, &cursor->shape, &page, level, at, true, NULL, cursor);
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
	cursor->slices = (meta->common.compat_flags & SIFT_F24_DERIVED_PAYLOAD_SLICES) != 0;
	if (meta->nderived_links > MaxAllocSize / sizeof(SiftDerivedRecord))
		SIFT_CORRUPT(index, "The preaggregate granule directory has too many records.");
	cursor->shape.nrecords = meta->nderived_links;
	cursor->shape.v3 = (meta->common.compat_flags & SIFT_F23_DERIVED_DIR_V3) != 0;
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
	read_node(cursor->index, cursor->branch.v2[level][at % shape->fan], cursor->generation,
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
	if (result->link.src_gen == gen && result->granule <= granule && sift_derived_record_end(ledger, result) > granule)
		return result;
	cursor->wanted = gen;
	cursor->granule = granule;
	if (cursor->shape.v3)
		return sift_derived_v3_cursor_find(cursor, ledger, gen, granule, result, load_v3_child);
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
	return sift_derived_cursor_leaf_bsearch(cursor, ledger, gen, granule, result);
}

void
sift_derived_dir_read(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger, bool header_only,
					 SiftDerivedRecord *first)
{
	const uint32 n = meta->nderived_links;
	const bool packed = (meta->common.compat_flags & SIFT_F21_PREAGG_GRANULE_RANGES) != 0;
	const bool slices = (meta->common.compat_flags & SIFT_F24_DERIVED_PAYLOAD_SLICES) != 0;
	DirShape shape = {0};

	if (n > MaxAllocSize / sizeof(SiftDerivedRecord))
		SIFT_CORRUPT(index, "The preaggregate granule directory has too many records.");
	shape.nrecords = n;
	shape.v3 = (meta->common.compat_flags & SIFT_F23_DERIVED_DIR_V3) != 0;
	if (!header_only)
	{
#ifdef SIFT_TESTING
		sift_test_full_ledger_walks++;
#endif
		/* check-memory: allow the records and directory pages named by the anchor */
		ledger->directory = true;
		if (ledger->input == NULL)
			ledger->records = palloc_array(SiftDerivedRecord, Max(n, 1));
	}
	read_node(index, meta->derived_link_blk, meta->derived_link_gen, &shape, ledger, -1, 0, header_only, first, NULL);
	if (header_only)
	{
		if (first != NULL && n > 0)
			check_record(index, ledger, first, NULL, packed, slices, false);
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
	{
		const SiftDerivedRecord *cur = sift_derived_get(ledger, i, &pair[i % 2]);
		const SiftDerivedRecord *prev = i ? &pair[1 - i % 2] : NULL;

		check_record(index, ledger, cur, prev, packed, slices, false);
		if (!sift_derived_is_synthetic_gen(cur->link.src_gen) &&
			(prev == NULL || prev->link.src_gen != cur->link.src_gen))
			ledger->gens++;
		ledger->has_batch_cd |= (cur->link.flags & SIFT_DERIVED_BATCH_CD) != 0;
	}
	ledger->gens_valid = true;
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
	DerivedBranchEntry *seps;
	int level;
	const int *ordinals;
	const SiftDerivedRecord *leaf;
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
	const bool root = w->level == w->shape->levels - 1;
	const bool v3 = w->shape->v3;
	const Size entry_sz = w->level == 0 ? sizeof(SiftDerivedRecord) : v3 ? sizeof(DerivedBranchEntry) : sizeof(BlockNumber);
	const Size bytes = n * entry_sz;
	GranuleDirPage *page;

	sift_page_init_part(image, SIFT_PT_DERIVED_LINK, w->gen, 0);
	page = (GranuleDirPage *) SiftPageGetData(image);
	page->magic = v3 ? DERIVED_DIR_V3_MAGIC : w->shape->keyed ? KEYED_DIR_MAGIC : GRANULE_DIR_MAGIC;
	page->level = w->level;
	page->n = n;
	page->ordinal = at;
	const Size cert = !v3 && w->shape->keyed && root && w->ledger->lookup_certified ? LOOKUP_CERT_BYTES : 0;
	const Size extra = root ? (v3 ? sizeof(DerivedRootV3) : w->shape->keyed ? sizeof(SiftDerivedWatermark) + cert : 0) : 0;
	char *entries = page->entries + extra;

	if (root)
	{
		page->root = w->ledger->header;
		if (v3)
		{
			DerivedRootV3 v3root;

			sift_derived_v3_encode_root(w->ledger, &w->validated, &v3root);
			memcpy(page->entries, &v3root, sizeof(v3root));
		}
		else if (extra)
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
		memcpy(entries, w->leaf + (Size) p * LEAF_CAP, bytes);
	else if (v3 && w->level > 0 && n != 0)
		memcpy(entries, w->seps + w->shape->offset[w->level - 1] + at * w->shape->fan, bytes);
	else if (n != 0)
		memcpy(entries, node_items(w->ledger, w->shape, w->blocks, w->level, at), bytes);
	if (v3 && w->level == 0 && n != 0)
	{
		const SiftDerivedRecord *last = ((const SiftDerivedRecord *) entries) + n - 1;

		w->seps[w->shape->offset[0] + at] = (DerivedBranchEntry) {
			.max_src_gen = last->link.src_gen,
			.max_subkey = sift_derived_record_max_subkey(w->ledger, last),
			.child_blk = blocks[p],
			.subtree_records = (uint32) n
		};
	}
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
layout(const SiftDerivedLedger *ledger, const SiftDerivedLedger *previous, const DirShape *old, bool v3)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, layout_visits, count));
	const int full = Max(1, (ledger->n + LEAF_CAP - 1) / LEAF_CAP);
	const int root_leaf_cap = v3 ? (int) V3_ROOT_LEAF_CAP :
		ledger->lookup_certified ? (int) CERT_ROOT_LEAF_CAP : (int) LEAF_CAP;
	const int min_leaves = ledger->n > root_leaf_cap ? Max(2, full) : full;
	int *end;
	int *prior;
	int leaves = 0;
	int start = 0;
	int next = 0;
	int match = -1;
	SiftDerivedRecord fence;

#ifdef SIFT_TESTING
	if (ledger->legacy == 21)
		return shape_of(ledger->n, full, NULL, false, false, false);
#endif
	if (min_leaves == 1 || !old->levels || !previous->n)
	{
		if (min_leaves == 2 && full == 1)
		{
			end = palloc_array(int, 2);
			end[0] = root_leaf_cap;
			end[1] = ledger->n;
			return shape_of(ledger->n, 2, end, true, ledger->lookup_certified, v3);
		}
		return shape_of(ledger->n, min_leaves, NULL, true, ledger->lookup_certified, v3);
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
		(leaves == 1 ? root_leaf_cap : (int) LEAF_CAP))
		leaves--;
	else
		prior[leaves] = match;
	end[leaves++] = ledger->n;
	if (leaves == 1 && end[0] > root_leaf_cap)
	{
		prior[1] = -1;
		end[0] = root_leaf_cap;
		end[1] = ledger->n;
		leaves = 2;
	}
	DirShape shape = shape_of(ledger->n, leaves, end, true, ledger->lookup_certified, v3);

	shape.prior = prior;
	return shape;
}

#include "core/u64set.h"

/* Count ledger leaf and branch pages that copy-on-write below `below` will rewrite. */
uint32
sift_derived_dir_touched_pages(const SiftDerivedLedger *previous, const SiftDerivedRecord *records,
							   const SiftU64Set *moved_gens, BlockNumber below)
{
	if (previous == NULL || previous->nblocks <= 1 || !previous->keyed || previous->nleaves <= 0)
		return (uint32) Max(previous ? previous->nblocks : 1, 1);

	const DirShape shape = shape_of(previous->n, previous->nleaves, previous->leaf_end, true,
									previous->lookup_certified, previous->v3);
	bool	   *dirty = palloc0_array(bool, shape.npages);
	uint32		touched = 0;

	for (int at = 0; at < shape.count[0]; at++)
	{
		const int	idx = shape.offset[0] + at;
		bool		hit = previous->blocks[idx] >= below;

		if (!hit && moved_gens != NULL && records != NULL)
		{
			const int	start = leaf_start(&shape, at);
			const int	end = start + entry_count(&shape, 0, at);

			for (int r = start; r < end; r++)
			{
				bool found = false;

				if (records[r].link.derived_gen != 0)
					(void) sift_u64set_probe(moved_gens, records[r].link.derived_gen, &found);
				if (found)
				{
					hit = true;
					break;
				}
			}
		}
		dirty[idx] = hit;
		if (hit)
			touched++;
	}
	for (int level = 1; level < shape.levels; level++)
	{
		for (int at = 0; at < shape.count[level]; at++)
		{
			const int	idx = shape.offset[level] + at;
			bool		hit = previous->blocks[idx] >= below || level == shape.levels - 1;

			if (!hit)
			{
				const int	c0 = at * shape.fan;
				const int	c1 = Min(c0 + shape.fan, shape.count[level - 1]);

				for (int c = c0; c < c1; c++)
				{
					if (dirty[shape.offset[level - 1] + c])
					{
						hit = true;
						break;
					}
				}
			}
			dirty[idx] = hit;
			if (hit)
				touched++;
		}
	}
	pfree(dirty);
	return Max(touched, 1);
}

BlockNumber
sift_derived_dir_write(Relation index, const SiftDerivedLedger *ledger, const SiftDerivedLedger *previous, uint64 gen,
					   SiftUncommittedGuard *guard, BlockNumber **blocks, int *nblocks, BlockNumber below)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, derived_dir_write_visits, count));
#ifdef SIFT_TESTING
	const bool v3 = ledger->legacy == 0;
#else
	const bool v3 = true;
#endif
	const DirShape old = previous != NULL && previous->keyed ?
		shape_of(previous->n, previous->nleaves, previous->leaf_end, true, previous->lookup_certified, previous->v3) : (DirShape) {0};
	const bool validate = below == InvalidBlockNumber && old.levels && old.v3 == v3 && ledger->input && ledger->input == previous->input &&
		(v3 || ((ledger->lookup_certified == previous->lookup_certified || previous->nleaves <= (int) CERT_BRANCH_CAP) &&
		 !(ledger->lookup_certified && old.levels == 1 && ledger->n > (int) CERT_ROOT_LEAF_CAP)));
	const DirShape shape = validate ? old : layout(ledger, previous, &old, v3);
	/* check-memory: allow one block reference per directory page */
	BlockNumber *pages = palloc_array(BlockNumber, shape.npages + epoch_pages(ledger->validated.count));
	DerivedBranchEntry *seps = shape.v3 ? palloc0_array(DerivedBranchEntry, shape.npages) : NULL;
	DirWrite w = {.ledger = ledger,.shape = &shape,.blocks = pages,.seps = seps,.gen = gen};

	SiftDerivedRecord *leaf = ledger->output != NULL ?
		palloc_array(SiftDerivedRecord, (Size) MAX_GENERIC_XLOG_PAGES * LEAF_CAP) : NULL;
	SiftDerivedRecord *before = previous != NULL && previous->input != NULL ?
		palloc_array(SiftDerivedRecord, LEAF_CAP) : NULL;

	w.validated = (!shape.v3 && ledger->resume.src_gen != 0) ? (SiftDerivedWatermark) {0} : ledger->validated;
	const int top = shape.levels - 1;
	const Size root_extra = shape.v3 ? sizeof(DerivedRootV3) :
		sizeof(w.validated) + (ledger->lookup_certified ? LOOKUP_CERT_BYTES : 0);
	const Size root_entry_sz = top ? (shape.v3 ? sizeof(DerivedBranchEntry) : sizeof(BlockNumber)) : sizeof(SiftDerivedRecord);
	const Size root_bytes = DIR_HEADER + root_extra + entry_count(&shape, top, 0) * root_entry_sz;

	w.validated.head = InvalidBlockNumber;
	if (w.validated.count > 0 && (top > 0 || root_bytes + inline_epochs(&w.validated) > SIFT_PAGE_PAYLOAD))
		w.validated.head = write_epochs(index, ledger, previous, gen, guard, pages + shape.npages, below);
	if (leaf != NULL && ledger->output->records != NULL)
		sift_spool_rewind(ledger->output->records);
	if (validate)
	{
		memcpy(pages, previous->blocks, (shape.npages - 1) * sizeof(*pages));
		if (shape.v3 && top > 0)
			sift_derived_v3_read_root_branches(index, previous->root_blk, 0,
											   seps + shape.offset[top - 1], entry_count(&shape, top, 0));
	}
	for (int level = validate ? shape.levels - 1 : 0; level < shape.levels; level++)
	{
		BlockNumber pending[64];
		int ordinals[lengthof(pending)];
		int nwrites = 0;

		const bool streaming = level == 0 && ledger->output != NULL;
		const int batch_max = streaming ? MAX_GENERIC_XLOG_PAGES : (int) lengthof(pending);

		w.leaf = streaming ? leaf : NULL;
		w.level = level;
		w.ordinals = ordinals;
		for (int at = 0; at < shape.count[level]; at++)
		{
			BlockNumber *out = &pages[shape.offset[level] + at];
			const int n = entry_count(&shape, level, at);
			const Size bytes = n * (level == 0 ? sizeof(SiftDerivedRecord) : sizeof(BlockNumber));
			const int was = level == 0 && shape.prior ? shape.prior[at] : at;
			SiftDerivedRecord *cur = w.leaf != NULL ? leaf + (Size) nwrites * LEAF_CAP : NULL;

			if (cur != NULL)
			{
				if (ledger->output->records != NULL)
					sift_spool_read(ledger->output->records, cur, bytes);
				else
					for (int i = 0; i < n; i++)
					{
						const uint8 *record;
						uint32 len;
						const bool found = sift_bsort_next_raw(ledger->output->sort, &record, &len);

						SIFT_INVARIANT(found && len == sizeof(SiftDerivedRecord),
									   "read a sorted granule directory record");
						memcpy(cur + i, record, len);
					}
			}
			if (level == 0)
			{
				DerivedPayloadSlice slice = {.start = leaf_start(&shape, at),.count = n,.prior_leaf = was};

				if (shape.keyed && shape.v3 == old.v3 && level + 1 < Min(shape.levels, old.levels) &&
					was >= 0 && was < old.count[0] && n == entry_count(&old, 0, was))
				{
					const void *items = cur != NULL ? (const void *) cur : node_items(ledger, &shape, pages, 0, at);
					const void *prior;

					if (before != NULL)
					{
						sift_spool_seek(previous->input, leaf_start(&old, was) * sizeof(*before));
						sift_spool_read(previous->input, before, bytes);
						prior = before;
					}
					else
						prior = node_items(previous, &old, previous->blocks, 0, was);
					if (memcmp(items, prior, bytes) == 0 &&
						(below == InvalidBlockNumber || previous->blocks[old.offset[0] + was] < below))
					{
						slice.block = previous->blocks[old.offset[0] + was];
						slice.reused = true;
						if (shape.v3 && n > 0)
						{
							const SiftDerivedRecord *last = ((const SiftDerivedRecord *) items) + n - 1;

							slice.sep = (DerivedBranchEntry) {
								.max_src_gen = last->link.src_gen,
								.max_subkey = sift_derived_record_max_subkey(ledger, last),
								.child_blk = slice.block,
								.subtree_records = (uint32) n
							};
							seps[shape.offset[0] + at] = slice.sep;
						}
#ifdef SIFT_TESTING
						sift_link_reused++;
#endif
						*out = slice.block;
						continue;
					}
				}
			}
			else if (shape.v3)
			{
				if (sift_derived_v3_branch_reusable(&shape, &old, pages, previous->blocks, level, at, n) &&
					(below == InvalidBlockNumber || previous->blocks[old.offset[level] + at] < below))
				{
#ifdef SIFT_TESTING
					sift_link_reused++;
#endif
					*out = previous->blocks[old.offset[level] + at];
					seps[shape.offset[level] + at] = sift_derived_v3_branch_summary(
						seps + shape.offset[level - 1] + at * shape.fan, n, *out);
					continue;
				}
			}
			else if (shape.keyed && !old.v3 && level + 1 < Min(shape.levels, old.levels) &&
					 was >= 0 && was < old.count[level] && n == entry_count(&old, level, was))
			{
				const void *items = node_items(ledger, &shape, pages, level, at);
				const void *prior = node_items(previous, &old, previous->blocks, level, was);

				if (memcmp(items, prior, bytes) == 0 &&
					(below == InvalidBlockNumber || previous->blocks[old.offset[level] + was] < below))
				{
#ifdef SIFT_TESTING
					sift_link_reused++;
#endif
					*out = previous->blocks[old.offset[level] + was];
					continue;
				}
			}
			*out = pending[nwrites] = sift_uncommitted_guard_alloc_meta(guard, index);
			if (shape.v3 && level > 0)
				seps[shape.offset[level] + at] = sift_derived_v3_branch_summary(
					seps + shape.offset[level - 1] + at * shape.fan, n, *out);
			ordinals[nwrites] = at;
			nwrites++;
			/* Buffer up to MAX_GENERIC_XLOG_PAGES streamed leaves so each batch commits in one GenericXLog record. */
			if (nwrites == batch_max)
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
