#include "postgres.h"

#include "access/htup_details.h"
#include "commands/tablespace.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "storage/fd.h"
#include "utils/guc.h"
#include "utils/memutils.h"
#include "utils/wait_event.h"

#include "col/f2/cache.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/f2.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/l0/slab.h"
#include "col/f2/part/vis.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "col/f2/slab_view.h"
#include "col/f2/store/store.h"
#include "core/f2/gate.h"
#include "core/f2/manifest/int.h"
#include "core/cmp.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/xid_cache.h"
#include "table/f2/col_delta/batch_enc.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/gcache.h"

/* A fixed address space that uses a resident prefix and one buffer for the rest, backed by a sparse temporary file. */
typedef struct RemapPages
{
	char	   *resident;
	Size		bytes;
	PGAlignedBlock *page;
	off_t		offset;
	File		file;
	bool		dirty;
} RemapPages;

typedef struct MoveSlot
{
	uint64		gen;
	uint64		row;
	uint64		tid;
	uint64		seq;
} MoveSlot;

StaticAssertDecl(BLCKSZ % sizeof(MoveSlot) == 0, "move slots must fit within pages");

#define LIVE_GENERATION UINT64_MAX
#define REMAP_WALK_BYTES (2 * BLCKSZ + sizeof(SiftColDeltaRecs))	/* the pages a chain walk reads into, on the stack */
#define REMAP_ALLOC_SLACK 64	/* the header of the AllocSet block and chunk of one allocation larger than a chunk */

typedef struct PartMoves
{
	RemapPages	pages;
	uint64		capacity;
	SiftXidCache *xc;
	const SiftPlanPartList *parts;
	Size		resident;
	uint64		records;
} PartMoves;

/*
 * The addresses a micro-slab holds as the snapshot of the validation sees them, read once for each head the slab has. The transactions that wrote the candidates' entries committed
 * before that snapshot, so a read during the validation has them all: an address it lacks is in no later read of that head either.
 */
typedef struct SlabTids
{
	uint64		part_id;
	BlockNumber head;
	int			n;
	uint64	   *tids;			/* ascending; NULL when work_mem has no room for them */
} SlabTids;

struct SiftCdiValidation
{
	MemoryContext cx;
	MemoryContext visit;		/* of each lookup, reset after it */
	Snapshot	snapshot;
	SiftXidCache xc;
	RemapPages	tids;
	uint64		version;
	bool		built;
	List	   *slabs;			/* of SlabTids */
#ifdef SIFT_TESTING
	Size		peak;
	uint64		slab_reads;
#endif
};

static void
remap_pages_init(RemapPages *pages, Size bytes)
{
	*pages = (RemapPages) {.bytes = bytes,.offset = -1,.file = -1};
}

static void
remap_pages_close(RemapPages *pages)
{
	if (pages->file >= 0)
		FileClose(pages->file);
	if (pages->page != NULL)
		pfree(pages->page);
	if (pages->resident != NULL)
		pfree(pages->resident);
}

static void
remap_pages_flush(RemapPages *pages)
{
	if (pages->file < 0)
	{
		PrepareTempTablespaces();
		pages->file = OpenTemporaryFile(false);
	}
	if (FileWrite(pages->file, pages->page->data, BLCKSZ, pages->offset, WAIT_EVENT_BUFFILE_WRITE) != BLCKSZ)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not write validation remaps: %m")));
}

static void *
remap_pages_at(RemapPages *pages, uint64 pos, bool write)
{
	off_t		offset;
	ssize_t		nread;

	if (pos < pages->bytes)
	{
		if (pages->resident == NULL)
			pages->resident = palloc_extended(pages->bytes, MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);
		return pages->resident + pos;
	}
	pos -= pages->bytes;
	offset = (off_t) (pos - pos % BLCKSZ);
	if (pages->offset != offset)
	{
		if (pages->page == NULL)
			pages->page = palloc(sizeof(*pages->page));
		if (pages->dirty)
			remap_pages_flush(pages);
		nread = pages->file < 0 ? 0 : FileRead(pages->file, pages->page->data, BLCKSZ, offset, WAIT_EVENT_BUFFILE_READ);
		if (nread < 0)
			ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not read validation remaps: %m")));
		if (nread != BLCKSZ)
			memset(pages->page->data + nread, 0, BLCKSZ - nread);
		pages->offset = offset;
		pages->dirty = false;
	}
	pages->dirty |= write;
	return pages->page->data + pos % BLCKSZ;
}

/* Slot hashes live only until one partition's latest moves have been added to the exact heap-address bitmap. */
static uint64
slot_pos(PartMoves *moves, uint64 gen, uint64 row)
{
	uint64		mask = moves->capacity - 1;

	for (uint64 i = sift_fmix64(gen ^ (row * SIFT_FIB64)) & mask;; i = (i + 1) & mask)
	{
		const MoveSlot *slot = remap_pages_at(&moves->pages, i * sizeof(MoveSlot), false);

		if (slot->gen == 0 || (slot->gen == gen && slot->row == row))
			return i * sizeof(MoveSlot);
	}
}

static bool
slot_find(PartMoves *moves, MoveSlot item, bool insert)
{
	uint64		pos = slot_pos(moves, item.gen, item.row);
	const MoveSlot *slot = remap_pages_at(&moves->pages, pos, false);
	bool		found = slot->gen != 0;

	if (insert && (!found || slot->seq < item.seq))
		*(MoveSlot *) remap_pages_at(&moves->pages, pos, true) = item;
	return found;
}

static bool
tid_bit(RemapPages *pages, uint64 tid, bool insert)
{
	uint64		bit = (tid >> 16) * MaxHeapTuplesPerPage + (uint16) tid - 1;
	uint8		mask = (uint8) (1U << (bit % 8));
	uint8	   *byte = remap_pages_at(pages, bit / 8, insert);

	if (insert)
		*byte |= mask;
	return (*byte & mask) != 0;
}

static void
part_moves_start(PartMoves *moves)
{
	for (int p = 0; p < moves->parts->nparts; p++)
		slot_find(moves, (MoveSlot) {.gen = moves->parts->parts[p].part_gen,.row = LIVE_GENERATION,.tid = (uint64) p}, true);
}

static void
part_moves_page(void *arg, const char *page, int depth)
{
	PartMoves  *moves = arg;
	SiftColDeltaRecs recs;
	SiftColDeltaEntryHdr h;
	const uint8 *rec;
	uint64		seq = (uint64) depth << 32;

	sift_col_delta_recs_init_hdrs(&recs, sift_col_delta_page_first(page), sift_col_delta_page_end(page));
	for (; sift_col_delta_recs_next(&recs, &rec, &h); seq++)
	{
		SiftColDeltaPatch col;

		if ((h.flags & SIFT_CDENT_FLAG_LEAF_ADDR) == 0 || h.ncols == 0 || !sift_vis_inserted_cached(moves->xc, h.xmin, h.cid))
			continue;
		if (rec == NULL)
			sift_col_delta_recs_patch(&recs, 0, &col);
		else if (sift_col_delta_decode_col(rec + sizeof(h), rec + h.rec_bytes, &col) == NULL)
			continue;
		if (col.attnum != SIFT_CD_ATT_TID_REMAP)
			continue;
		if (moves->records++ == 0)
			part_moves_start(moves);
		if (slot_find(moves, (MoveSlot) {.gen = h.part_gen,.row = LIVE_GENERATION}, false))
			slot_find(moves, (MoveSlot) {.gen = h.part_gen,.row = (uint64) h.granule_id << 16 | h.row_ordinal,.tid = (uint64) col.val.i,.seq = seq}, true);
	}
}

/* A row the reference snapshot sees deleted has no address: its latest move gives the new one to no row */
static bool
move_deleted(Relation index, const SiftPartitionEntry *entry, PartMoves *moves, const MoveSlot *move)
{
	int			p = (int) ((const MoveSlot *) remap_pages_at(&moves->pages, slot_pos(moves, move->gen, LIVE_GENERATION), false))->tid;
	SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_pin_open(index, sift_f2_store_open(index), &moves->parts->parts[p], (uint32) entry->part_id));
	const SiftDvGran *dg = sift_f2_pin_dv_granule(index, pin, (uint32) (move->row >> 16));
	bool		deleted = dg != NULL && sift_dv_row_deleted(dg, (uint16) move->row, moves->xc);

	sift_f2_pin_unhold(pin);
	return deleted;
}

static void
count_part_moves(void *arg, const char *page, int depth pg_attribute_unused())
{
	uint64	   *n = arg;

	*n += sift_col_delta_page_hdr(page)->nentries;
}

static void
collect_part(Relation index, const SiftPartitionEntry *entry, const SiftColDeltaAnchor *anchor, PartMoves *moves,
			 RemapPages *tids, uint64 version)
{
	SiftColDeltaDiskReader disk = {.rel = index,.part_id = (uint32) entry->part_id,.snap_manifest_ver = version};
	SiftColDeltaPageReader reader = sift_col_delta_disk_reader(&disk);
	uint64		bound = moves->parts->nparts;
	uint64		bytes;
	const char *why;

	/* The head can grow between passes. New appends are outside the reference snapshot. */
	why = sift_col_delta_walk_reverse(anchor, &reader, count_part_moves, &bound);
	if (why != NULL)
		SIFT_CORRUPT(index, "%s (partition %llu).", why, (unsigned long long) entry->part_id);
	moves->capacity = pg_nextpower2_64(2 * bound);
	bytes = moves->capacity * sizeof(MoveSlot);
	remap_pages_init(&moves->pages, Min(bytes, moves->resident));
	why = sift_col_delta_walk_reverse(anchor, &reader, part_moves_page, moves);
	if (why != NULL)
		SIFT_CORRUPT(index, "%s (partition %llu).", why, (unsigned long long) entry->part_id);

	for (uint64 i = 0; moves->records > 0 && i < moves->capacity; i++)
	{
		MoveSlot	slot = *(const MoveSlot *) remap_pages_at(&moves->pages, i * sizeof(slot), false);
		uint16		off = (uint16) slot.tid;

		if (i % (BLCKSZ / sizeof(slot)) == 0)
			CHECK_FOR_INTERRUPTS();
		if (slot.gen == 0 || slot.row == LIVE_GENERATION)
			continue;
		if (!OffsetNumberIsValid(off) || off > MaxHeapTuplesPerPage)
			SIFT_CORRUPT(index, "a column delta remaps a row to an invalid heap offset");
		if (!move_deleted(index, entry, moves, &slot))
			tid_bit(tids, slot.tid, true);
	}
}

/* What work_mem leaves to the slots' resident prefix and the slab addresses, beyond what the context has, the bitmap's page, the slots' spill page and the walk's pages. */
static Size
validation_room(SiftCdiValidation *c)
{
	Size		limit = (Size) work_mem * 1024;
	Size		used = MemoryContextMemAllocated(c->cx, false) + REMAP_WALK_BYTES + (c->tids.page == NULL ? BLCKSZ + REMAP_ALLOC_SLACK : 0) +
		BLCKSZ + 2 * REMAP_ALLOC_SLACK;

	return limit > used ? limit - used : 0;
}

static void
note_peak(SiftCdiValidation *c pg_attribute_unused())
{
#ifdef SIFT_TESTING
	c->peak = Max(c->peak, MemoryContextMemAllocated(c->cx, false) + REMAP_WALK_BYTES);
#endif
}

static void
build_moves(SiftCdiValidation *c, Relation index, const SiftPlanSnapshot *view, const SiftStructRead *read)
{
	MemoryContext old = MemoryContextSwitchTo(c->cx);
#ifdef SIFT_TESTING
	int			chains = 0;
	int			spilled = 0;
	uint64		records = 0;
#endif

	remap_pages_close(&c->tids);
	remap_pages_init(&c->tids, 0);
	for (int i = 0; i < view->npartitions; i++)
	{
		SiftPartitionEntry entry = view->partitions[i];
		const SiftPlanPartList *parts = &view->partlists[i];
		SiftPartTailView tv;
		PartMoves	moves = {.xc = &c->xc,.parts = parts};

		CHECK_FOR_INTERRUPTS();
		if (parts->nparts == 0 || ((entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0 &&
								  sift_partentry_disk_tail_blk(&entry) == InvalidBlockNumber))
			continue;
		if (!sift_part_tail_read_chain_at(read, &entry, view->manifest_version, UINT64_MAX, &tv) || !tv.has_col_delta)
			continue;
		moves.resident = validation_room(c) / BLCKSZ * BLCKSZ;
		collect_part(index, &entry, &tv.col_delta, &moves, &c->tids, view->manifest_version);
#ifdef SIFT_TESTING
		chains++;
		spilled += moves.pages.file >= 0;
		records += moves.records;
#endif
		note_peak(c);
		remap_pages_close(&moves.pages);
	}
	c->version = view->manifest_version;
	c->built = true;
#ifdef SIFT_TESTING
	if (chains > 0)
		elog(DEBUG1, "sift validation remaps: chains=%d scans=%d records=" UINT64_FORMAT " peak_bytes=%zu spilled_chains=%d",
			 chains, 2 * chains, records, c->peak, spilled);
#endif
	MemoryContextSwitchTo(old);
}

static bool
locate_moved(const SiftPlanSnapshot *view, const SiftStructRead *read, uint64 tid, SiftF2Loc *loc pg_attribute_unused(), void *arg)
{
	SiftCdiValidation *c = arg;
	MemoryContext old;
	bool		found;

	if (!c->built || c->version != view->manifest_version)
		build_moves(c, read->rel, view, read);
	if (c->tids.page == NULL)
		return false;

	old = MemoryContextSwitchTo(c->cx);
	found = tid_bit(&c->tids, tid, false);

	MemoryContextSwitchTo(old);
	return found;
}

SiftCdiValidation *
sift_cdi_validation_begin(Snapshot snapshot)
{
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift validation remaps", ALLOCSET_SMALL_SIZES);
	SiftCdiValidation *c = MemoryContextAllocZero(cx, sizeof(*c));

	c->cx = cx;
	c->visit = sift_mem_allocset_create(cx, "sift f2 visit");
	c->snapshot = snapshot;
	remap_pages_init(&c->tids, 0);
	sift_xid_cache_init(&c->xc, snapshot);
	return c;
}

void
sift_cdi_validation_end(SiftCdiValidation *c)
{
#ifdef SIFT_TESTING
	if (c->slab_reads > 0)
		elog(DEBUG1, "sift validation slabs: slabs=%d reads=" UINT64_FORMAT " peak_bytes=%zu", list_length(c->slabs), c->slab_reads, c->peak);
#endif
	remap_pages_close(&c->tids);
	MemoryContextDelete(c->cx);
}

static void
read_slab_tids(SiftCdiValidation *c, Relation index, const SiftF2Store *store, SlabTids *s, BlockNumber head)
{
	/* check-memory: allow bounded to one micro-slab: SIFT_L0_SLAB_MAX_PAGES pages */
	SiftRowBuf *rb = sift_rowbuf_new(&store->spec);
	Size		bytes;

	s->head = head;
	sift_l0_slab_read(index, s->part_id, head, rb, &store->spec, c->snapshot, NULL, NULL);
	if (s->tids != NULL)
		pfree(s->tids);
	s->tids = NULL;
	s->n = rb->n;
	bytes = Max(rb->n, 1) * sizeof(uint64);
	if (bytes + REMAP_ALLOC_SLACK <= validation_room(c))
	{
		s->tids = MemoryContextAlloc(c->cx, bytes);
		if (rb->n > 0)
			memcpy(s->tids, rb->tid, rb->n * sizeof(uint64));
		qsort(s->tids, rb->n, sizeof(uint64), sift_cmp_u64);
		note_peak(c);
	}
	sift_rowbuf_free(rb);
#ifdef SIFT_TESTING
	c->slab_reads++;
#endif
}

static SlabTids *
slab_tids_of(SiftCdiValidation *c, uint64 part_id)
{
	SlabTids   *s;

	foreach_ptr(SlabTids, t, c->slabs)
	{
		if (t->part_id == part_id)
			return t;
	}
	s = MemoryContextAllocZero(c->cx, sizeof(SlabTids));
	s->part_id = part_id;
	s->head = InvalidBlockNumber;
	c->slabs = lappend(c->slabs, s);
	return s;
}

static bool
slab_tids_hold(const SlabTids *s, uint64 tid)
{
	return bsearch(&tid, s->tids, s->n, sizeof(uint64), sift_cmp_u64) != NULL;
}

static bool
find_in_slab(Relation index, const SiftF2Store *store, const SiftPartitionEntry *e, BlockNumber head, uint64 tid, SiftF2Loc *loc, void *arg)
{
	SiftCdiValidation *c = arg;
	MemoryContext old = MemoryContextSwitchTo(c->cx);
	SlabTids   *s = slab_tids_of(c, e->part_id);

	MemoryContextSwitchTo(old);
	if (s->head != head)
		read_slab_tids(c, index, store, s, head);
	if (s->tids == NULL)
		return sift_f2_slab_locate_tid(index, store, e, head, tid, loc);
	if (!slab_tids_hold(s, tid))
		return false;
	*loc = (SiftF2Loc) {.entry = *e};
	return true;
}

/*
 * A row the reference snapshot sees alive at the address: written there, or moved there. The second lookup uses one manifest version for the raw part and its moves. A fold publishes
 * the moved address with its deleter.
 */
bool
sift_cdi_validation_holds(Relation index, SiftCdiValidation *c, uint64 tid)
{
	SiftF2Store *store = sift_f2_store_open(index);
	SiftF2Loc	loc;

	if (!sift_f2_locate_read_in(c->visit, index, store, tid, sift_f2_gcache_get, find_in_slab, c, &c->xc, &loc))
	{
		SIFT_F2_GATE(SIFT_F2_GATE_VALIDATE_MOVED);
		if (!sift_f2_locate_published_in(c->visit, index, store, tid, true, &c->xc, NULL, locate_moved, c, &loc))
			return false;
	}
	if (loc.gb != NULL)
		sift_f2_gbuf_unref(loc.gb);
	return true;
}
