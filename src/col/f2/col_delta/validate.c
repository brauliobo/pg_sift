#include "postgres.h"
#include "core/bounds.h"

#include "access/htup_details.h"
#include "access/parallel.h"
#include "commands/tablespace.h"
#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "storage/fd.h"
#include "utils/memutils.h"
#include "utils/wait_event.h"

#include "col/f2/cache.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/f2.h"
#include "col/f2/gbuf/gbuf.h"
#include "col/f2/l0/batch_codec.h"
#include "col/f2/l0/href_fetch.h"
#include "col/f2/part/vis.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "col/f2/store/store.h"
#include "core/f2/gate.h"
#include "core/f2/manifest/int.h"
#include "core/f2/manifest/walk.h"
#include "core/hash.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/xid_cache.h"
#include "table/f2/col_delta/batch_enc.h"
#include "table/f2/col_delta/dir.h"

/* A fixed address space that uses a resident prefix and one buffer for the rest, backed by a sparse temporary file. */
typedef struct RemapPages
{
	char	   *resident;
	Size		bytes;
	PGAlignedBlock *page;
	off_t		offset;
	File		file;
	bool		dirty;
	uint64		reads;
	uint64		writes;
	uint64		accesses;
} RemapPages;

typedef struct MoveSlot
{
	uint64		gen;
	uint64		row;
	uint64		tid;
	uint64		seq;
} MoveSlot;

StaticAssertDecl(BLCKSZ % sizeof(MoveSlot) == 0, "move slots must fit within pages");

#define VALIDATE_TID_KB 32
#define LIVE_GENERATION UINT64_MAX
#define REMAP_WALK_BYTES (2 * BLCKSZ + sizeof(SiftColDeltaRecs))	/* the pages a chain walk reads into, on the stack */
#define REMAP_RESIDENT_BYTES (2 * BLCKSZ)
StaticAssertDecl(REMAP_RESIDENT_BYTES + 2 * BLCKSZ + REMAP_WALK_BYTES <= 64 * 1024, "validation move workspace exceeds its grant");

typedef struct PartMoves
{
	RemapPages	pages;
	uint64		capacity;
	SiftXidCache *xc;
	const SiftPlanPartList *parts;
	uint64		records;
} PartMoves;

typedef struct SlabHead
{
	uint64		generation;
	BlockNumber head;
} SlabHead;

struct SiftCdiValidation
{
	MemoryContext cx;
	MemoryContext visit;
	SiftXidCache xc;
	RemapPages	tids;
	RemapPages	slabs;
	RemapPages	heads;
	uint64		version;
	bool		built;
	uint64		distinct;
	uint64		changes;
	uint64		slab_reads;
	uint64		insertions;
	uint64		probes;
	uint64		misses;
	uint64		remaps;
	Size		peak;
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
	pages->writes++;
	if (FileWrite(pages->file, pages->page->data, BLCKSZ, pages->offset, WAIT_EVENT_BUFFILE_WRITE) != BLCKSZ)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not write validation remaps: %m")));
}

static void *
remap_pages_at(RemapPages *pages, uint64 pos, bool write)
{
	off_t		offset;
	ssize_t		nread;

	pages->accesses++;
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
		pages->reads += pages->file >= 0;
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
	remap_pages_init(&moves->pages, Min(bytes, REMAP_RESIDENT_BYTES));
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

static Size
resident_bytes(const RemapPages *pages)
{
	return (pages->resident ? GetMemoryChunkSpace(pages->resident) : 0) + (pages->page ? GetMemoryChunkSpace(pages->page) : 0);
}

static void
note_peak(SiftCdiValidation *c)
{
	Size		bytes = MemoryContextMemAllocated(c->cx, false) + REMAP_WALK_BYTES;

	c->peak = Max(c->peak, bytes);
}

typedef struct SlabReader
{
	SiftCdiValidation *validation;
	Relation	index;
	const SiftPartSpec *spec;
	PGAlignedBlock image;
	bool		data;
} SlabReader;

#define SLAB_DECODER_BYTES (sizeof(SlabReader) + sizeof(SiftHrefIo) + sizeof(SiftL0ShardDirData) + sizeof(SiftL0TidScratch) + SIFT_L0_MICRO_MIN * sizeof(uint64))
StaticAssertDecl(SLAB_DECODER_BYTES <= 64 * 1024, "validation slab decoder exceeds its grant");

static void
copy_slab_page(void *arg, BlockNumber blk, const char *pg)
{
	sift_phase_visit(sift_resource_id(col_build_validate, copy_slab_page_visits, count));
	SlabReader *s = arg;

	s->data = SiftPageGetOpaque((Page) pg)->type == SIFT_PT_L0_SLAB && !sift_l0_page_is_dir(pg);
	if (!s->data)
		return;
	if (SIFT_L0_SL(pg)->magic != SIFT_L0_SLAB_MAGIC || !sift_l0_slab_sum_ok((Page) pg, false))
		SIFT_CORRUPT(s->index, "Block %u: damaged slab page.", blk);
	memcpy(s->image.data, pg, BLCKSZ);
	s->validation->slab_reads++;
}

static void
remember_tid(SiftCdiValidation *c, uint64 tid)
{
	tid_bit(&c->slabs, tid, true);
	c->insertions++;
}

/* Decode and page membership only after the slab buffer lock has been released. */
static void
visit_slab_page(void *arg, BlockNumber blk)
{
	sift_phase_visit(sift_resource_id(col_build_validate, visit_slab_page_visits, count));
	SlabReader *s = arg;
	SiftCdiValidation *c = s->validation;
	const char *pg = s->image.data;
	const SiftL0SlabPageData *sl = SIFT_L0_SL(pg);
	uint32		off = sizeof(*sl);

	if (!s->data)
		return;
	if (sift_l0_href_is(pg))
	{
		const SiftL0HeapRef *refs = SIFT_L0_HREF_PTR(pg);

		for (int r = 0; r < sl->page_rows; r++)
			if (sift_vis_inserted_cached(&c->xc, refs[r].xmin, 0))
				remember_tid(c, sift_f2_tid(&refs[r].ctid));
		return;
	}
	for (int i = 0; i < sl->nbatches; i++)
	{
		const SiftL0BatchHeader *b = sift_l0_page_batch_at(s->index, blk, i, SiftPageGetData(pg), SiftPageGetUsed((Page) pg), off);

		off += b->bytes;
		if (sift_vis_inserted_cached(&c->xc, b->xmin, b->cmin))
		{
			uint64		tids[SIFT_L0_MICRO_MIN];

			if (b->nrows > lengthof(tids))
				SIFT_CORRUPT(s->index, "Block %u: slab batch exceeds the micro-batch size.", blk);

			sift_l0_batch_tids(s->index, b, s->spec, tids);
			for (int r = 0; r < b->nrows; r++)
				remember_tid(c, tids[r]);
		}
	}
}

/* A committed root cannot be recycled while CIC holds the heap lock. A flush can move it to a part, but cannot revoke its coverage of the reference snapshot. */
static void
collect_slab(SlabReader *s, uint64 part_id, const SiftPartTailView *tv)
{
	SiftCdiValidation *c = s->validation;
	SlabHead   *prior;
	SiftHrefIo	io;
	SiftL0ScanVisitor visitor = {.page = copy_slab_page,.after_page = visit_slab_page,.ctx = s};

	if (!c->built && !BlockNumberIsValid(tv->l0_head))
		return;
	prior = remap_pages_at(&c->heads, part_id * sizeof(SlabHead), false);
	if ((prior->head == tv->l0_head && prior->generation == tv->tail_gen) ||
		(prior->head == 0 && !BlockNumberIsValid(tv->l0_head)))
		return;
	if (prior->head != 0)
		c->changes++;
	else
		c->distinct++;
	*(SlabHead *) remap_pages_at(&c->heads, part_id * sizeof(SlabHead), true) =
		(SlabHead) {.head = tv->l0_head,.generation = tv->tail_gen};
	if (!BlockNumberIsValid(tv->l0_head))
		return;
	sift_href_io_init(&io, s->index, (uint32) part_id);
	sift_l0_scan(&io.io, tv->l0_head, &visitor, true);
}

static void
build_membership(SiftCdiValidation *c, Relation index, const SiftPlanSnapshot *view)
{
	sift_phase_visit(sift_resource_id(col_build_validate, build_membership_visits, count));
	MemoryContext old = MemoryContextSwitchTo(c->cx);
	SlabReader	reader = {.validation = c,.index = index,.spec = &sift_f2_store_open(index)->spec};
#ifdef SIFT_TESTING
	int			chains = 0;
	int			spilled = 0;
	uint64		records = 0;
#endif

	remap_pages_close(&c->tids);
	remap_pages_init(&c->tids, 0);
	for (int i = 0; i < view->npartitions; i++)
	{
		const SiftPartitionEntry *entry = &view->partitions[i];
		const SiftPlanPartList *parts = &view->partlists[i];
		SiftPartTailView tv;
		PartMoves	moves = {.xc = &c->xc,.parts = parts};

		CHECK_FOR_INTERRUPTS();
		sift_part_tail_read_captured(index, entry, view->manifest_version, &tv);
		collect_slab(&reader, entry->part_id, &tv);
		if (parts->nparts == 0 || !tv.has_col_delta)
			continue;
		collect_part(index, entry, &tv.col_delta, &moves, &c->tids, view->manifest_version);
#ifdef SIFT_TESTING
		chains++;
		spilled += moves.pages.file >= 0;
		records += moves.records;
#endif
		note_peak(c);
		remap_pages_close(&moves.pages);
	}
	note_peak(c);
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
locate_member(const SiftPlanSnapshot *view, const SiftStructRead *read, uint64 tid, SiftF2Loc *loc pg_attribute_unused(), void *arg)
{
	SiftCdiValidation *c = arg;
	MemoryContext old;
	bool		found;

	SIFT_F2_GATE(SIFT_F2_GATE_VALIDATE_MOVED);
	if (!c->built || c->version != view->manifest_version)
		build_membership(c, read->rel, view);
	old = MemoryContextSwitchTo(c->cx);
	c->probes++;
	found = c->insertions && tid_bit(&c->slabs, tid, false);
	if (!found)
	{
		c->misses++;
		if (c->tids.page != NULL)
		{
			c->remaps++;
			found = tid_bit(&c->tids, tid, false);
		}
	}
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
	remap_pages_init(&c->slabs, sift_limit(validation_tid_kb, VALIDATE_TID_KB) * 1024);
	remap_pages_init(&c->heads, BLCKSZ);
	remap_pages_init(&c->tids, 0);
	sift_xid_cache_init(&c->xc, snapshot);
	return c;
}

void
sift_cdi_validation_end(SiftCdiValidation *c)
{
	Size		membership = resident_bytes(&c->slabs) + resident_bytes(&c->heads) + 2 * sizeof(RemapPages);

	note_peak(c);
	elog(DEBUG1, "sift validation slabs: heads=" UINT64_FORMAT " changed=" UINT64_FORMAT " pages=" UINT64_FORMAT
		 " tids=" UINT64_FORMAT " probes=" UINT64_FORMAT " misses=" UINT64_FORMAT " remaps=" UINT64_FORMAT
		 " reads=" UINT64_FORMAT " writes=" UINT64_FORMAT " prefix=%zu peak=%zu accesses=" UINT64_FORMAT " participant=%d membership=%zu decoder=%zu",
		 c->distinct, c->changes, c->slab_reads, c->insertions, c->probes, c->misses, c->remaps,
		 c->slabs.reads + c->heads.reads, c->slabs.writes + c->heads.writes, c->slabs.bytes, c->peak,
		 c->slabs.accesses + c->heads.accesses, ParallelWorkerNumber, membership, SLAB_DECODER_BYTES);
	remap_pages_close(&c->slabs);
	remap_pages_close(&c->heads);
	remap_pages_close(&c->tids);
	MemoryContextDelete(c->cx);
}

bool
sift_cdi_validation_holds(Relation index, SiftCdiValidation *c, uint64 tid)
{
	SiftF2Store *store = sift_f2_store_open(index);
	SiftF2Loc	loc;

	if (!sift_f2_locate_read_in(c->visit, index, store, tid, &c->xc, locate_member, c, &loc))
		return false;
	if (loc.gb != NULL)
		sift_f2_gbuf_unref(loc.gb);
	return true;
}
