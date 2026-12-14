/*
 * col/f2/pack.c - the maintenance step that packs tiny parts. A part whose every section is inline (SIFT_PART_FLAG_INLINE_STREAM) is a page of its own however few bytes it has; the
 * parts of level 1 and up that are at most SIFT_PACKED_SLOT_MAX_BYTES are written together as slots of sealed SIFT_PT_PACKED_PART pages, and the descriptor of each is swapped in the manifest to
 * name its slot, which releases the page the part had. A packed page with less than half of its bytes in use is packed again with the others. A page leaves with the commit that drops or swaps
 * its last part, so that no page is released while a descriptor names it.
 */
#include "core/host.h"
#include "core/bounds.h"

#include "commands/vacuum.h"
#include "port/pg_bitutils.h"
#include "storage/lmgr.h"

#include "col/f2/compact/compact.h"
#include "col/f2/meta.h"
#include "col/f2/part/format.h"
#include "col/f2/tail_int.h"
#include "core/cmp.h"
#include "core/errctx.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/fsm/release_guard.h"
#include "core/f2/manifest/owners.h"
#include "core/horizon.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "utils/memutils.h"

typedef struct PackCand
{
	uint64		part_id;
	uint8		key_lo[SIFT_BOUND_BYTES];
	SiftPartDesc d;
	uint16		len;
	BlockNumber from;			/* the packed page the part is a slot of, InvalidBlockNumber: it has a page of its own */
	int			bin;
} PackCand;

typedef struct PackBin
{
	uint32		used;
	int			n;
} PackBin;

static int
cand_len_desc(const void *a, const void *b)
{
	return (int) ((const PackCand *) b)->len - (int) ((const PackCand *) a)->len;
}

static int
cand_bin_cmp(const void *a, const void *b)
{
	int			d = ((const PackCand *) a)->bin - ((const PackCand *) b)->bin;

	return d != 0 ? d : cand_len_desc(a, b);
}

static int
cand_from_cmp(const void *a, const void *b)
{
	BlockNumber x = ((const PackCand *) a)->from,
				y = ((const PackCand *) b)->from;

	return x < y ? -1 : x > y;
}

static void
survey_part(Relation rel, const SiftPartitionEntry *e, const SiftPartDesc *d, PackCand **cands, int *nc, int *cap)
{
	bool		packed = (d->flags & SIFT_PART_FLAG_PACKED_SLOT) != 0;
	uint32		len = 0;

	if (!sift_part_packable(d))
		return;
	if (sift_part_inline_image(rel, d, (uint32) e->part_id, &len) == NULL || len > SIFT_PACKED_SLOT_MAX_BYTES)
		return;
	if (*nc == *cap)
		*cands = repalloc(*cands, (*cap *= 2) * sizeof(PackCand));
	(*cands)[(*nc)++] = (PackCand) {.part_id = e->part_id,.d = *d,.len = len,.from = packed ? d->header_blk : InvalidBlockNumber};
	memcpy((*cands)[*nc - 1].key_lo, e->key_lo, SIFT_BOUND_BYTES);
}

/* The standalone tiny parts, and the parts of the packed pages that are less than half in use */
static PackCand *
survey(Relation rel, int *n)
{
	SiftManifestRead mr = sift_manifest_read_packable(rel);
	MemoryContext tmp = sift_mem_allocset_create(CurrentMemoryContext, "sift pack survey");
	int			cap = 64,
				nc = 0,
				keep = 0;
	PackCand   *cands = palloc(cap * sizeof(PackCand));

	for (int i = 0; i < mr.n; i++)
	{
		int			np;
		SiftPartDesc *parts;

		parts = sift_manifest_read_parts(rel, &mr.entries[i], &np);

		for (int p = 0; p < np; p++)
		{
			MemoryContext old = MemoryContextSwitchTo(tmp);

			survey_part(rel, &mr.entries[i], &parts[p], &cands, &nc, &cap);
			MemoryContextSwitchTo(old);
			MemoryContextReset(tmp);
		}
		pfree(parts);
	}
	qsort(cands, nc, sizeof(PackCand), cand_from_cmp);
	for (int i = 0, j; i < nc; i = j)
	{
		uint32		live = sizeof(SiftPackedPageData);

		for (j = i; j < nc && cands[j].from == cands[i].from; j++)
			live += MAXALIGN(cands[j].len);
		if (cands[i].from == InvalidBlockNumber || live < SIFT_PAGE_PAYLOAD / 2)
			for (int k = i; k < j; k++)
				cands[keep++] = cands[k];
	}
	MemoryContextDelete(tmp);
	pfree(mr.entries);
	*n = keep;
	return cands;
}

/* The room a bin has left for a part, 0 when it holds the most slots a page names */
static uint32
bin_room(const PackBin *b)
{
	uint32		used = MAXALIGN(b->used);

	return b->n < SIFT_PACKED_MAX_SLOTS && used < SIFT_PAGE_PAYLOAD ? SIFT_PAGE_PAYLOAD - used : 0;
}

/* First fit, the longest first: the bin of each candidate; a tree of the greatest room under each node finds the first bin a part fits in without looking at the others */
static int
assign_bins(PackCand *cands, int n, PackBin *bins)
{
	uint32		leaves = pg_nextpower2_32(Max(n, 1));
	uint32	   *room = palloc0(2 * leaves * sizeof(uint32));
	int			nbins = 0;

	qsort(cands, n, sizeof(PackCand), cand_len_desc);
	for (int i = 0; i < n; i++)
	{
		uint32		v = 1;
		int			b;

		if (room[1] < cands[i].len)
		{
			b = nbins++;
			bins[b] = (PackBin) {.used = sizeof(SiftPackedPageData)};
		}
		else
		{
			while (v < leaves)
				v = room[v << 1] >= cands[i].len ? v << 1 : (v << 1) | 1;
			b = (int) (v - leaves);
		}
		bins[b].used = MAXALIGN(bins[b].used) + cands[i].len;
		bins[b].n++;
		cands[i].bin = b;
		for (v = leaves + b, room[v] = bin_room(&bins[b]); v > 1; v >>= 1)
			room[v >> 1] = Max(room[v], room[v ^ 1]);
	}
	pfree(room);
	qsort(cands, n, sizeof(PackCand), cand_bin_cmp);
	return nbins;
}

/* The pages a batch is read from: packing it is worth it when they are at least two */
static int
source_pages(const PackCand *c, int n)
{
	int			pages = 0;

	for (int i = 0; i < n; i++)
	{
		bool		seen = false;

		for (int k = 0; k < i && c[i].from != InvalidBlockNumber; k++)
			seen |= c[k].from == c[i].from;
		pages += !seen;
	}
	return pages;
}

/* The parts of the batch that sit in the partition of the slots' first part still as the batch read them: the descriptors the commit expects and the ones it puts in their place */
static int
swap_prepare(const PackCand *c, const int *slots, int n, const SiftPartDesc *parts, int np, SiftPartDesc **targets, SiftPartDesc *upd, SiftPartDesc *expect,
			 SiftExtent *rel_ext, int *nrel)
{
	int			nupd = 0;

	for (int k = 0; k < n; k++)
	{
		const PackCand *cand = &c[slots[k]];
		int			p = 0;

		while (p < np && parts[p].part_gen != cand->d.part_gen)
			p++;
		if (p == np || parts[p].header_blk != cand->d.header_blk)
			continue;
		expect[nupd] = upd[nupd] = parts[p];
		targets[slots[k]] = &upd[nupd];
		nupd++;
		if (cand->from == InvalidBlockNumber)
			rel_ext[(*nrel)++] = (SiftExtent) {cand->d.header_blk, 1};
	}
	return nupd;
}

/* The slots of a batch that name parts of one partition */
typedef struct PackGroup
{
	uint64		part_id;
	int			slots[SIFT_PACKED_MAX_SLOTS];
	int			n;
	bool		compact_locked;
	bool		part_locked;
} PackGroup;

static int
by_part_lock(const void *a, const void *b)
{
	return SIFT_CMP3(((const PackGroup *) a)->part_id, ((const PackGroup *) b)->part_id);
}

/* Group slots in ascending partition ID order for the change locks. */
static int
group_slots(const PackCand *c, int n, PackGroup *groups)
{
	bool		grouped[SIFT_PACKED_MAX_SLOTS] = {false};
	int			ng = 0;

	for (int i = 0; i < n; i++)
	{
		if (grouped[i])
			continue;
		groups[ng] = (PackGroup) {.part_id = c[i].part_id};
		for (int j = i; j < n; j++)
			if (!grouped[j] && c[j].part_id == c[i].part_id)
			{
				grouped[j] = true;
				groups[ng].slots[groups[ng].n++] = j;
			}
		ng++;
	}
	qsort(groups, ng, sizeof(PackGroup), by_part_lock);
	return ng;
}

static void
write_bins(Relation rel, const PackCand *c, int n, const SiftPackItem *items, SiftPartDesc **targets, SiftUncommittedGuard *guard)
{
	sift_phase_visit(sift_resource_id(col_pack_publish, write_bins_visits, count));
	for (int i = 0, end; i < n; i = end)
	{
		bool		live = false;

		for (end = i; end < n && c[end].bin == c[i].bin; end++)
			live |= targets[end] != NULL;
		if (!live)
			continue;

		BlockNumber blk = sift_pack_write(rel, &items[i], end - i);

		sift_uncommitted_guard_track_blocks(guard, &blk, 1);
		for (int k = i; k < end; k++)
			if (targets[k])
			{
				targets[k]->header_blk = blk;
				targets[k]->flags = (targets[k]->flags & ~(SIFT_PART_FLAG_PACKED_SLOT | SIFT_PART_PACK_SLOT_MASK)) | SIFT_PART_PACK_FLAGS(k - i);
			}
	}
}

/* The slots of a batch leave their pages in one commit of the manifest for all their partitions (those whose compaction is not running): the parts swapped */
static int
swap_to_slots(Relation rel, const PackCand *c, int n, const SiftPackItem *items,
			  SiftUncommittedGuard *guard, volatile bool *committed)
{
	sift_phase_visit(sift_resource_id(col_pack_publish, swap_to_slots_visits, count));
	PackGroup	groups[SIFT_PACKED_MAX_SLOTS];
	SiftPartDesc *targets[SIFT_PACKED_MAX_SLOTS] = {NULL};
	SiftPartitionEntry entries[SIFT_PACKED_MAX_SLOTS];
	SiftManifestEdit edits[SIFT_PACKED_MAX_SLOTS];
	SiftPartDesc upd[SIFT_PACKED_MAX_SLOTS],
				expect[SIFT_PACKED_MAX_SLOTS];
	SiftExtent	rel_ext[SIFT_PACKED_MAX_SLOTS];
	int			ng = group_slots(c, n, groups),
				nedits = 0,
				nupd = 0,
				nrel = 0;

	PG_TRY();
	{
		for (int g = 0; g < ng; g++)
			groups[g].compact_locked = sift_part_lock_acquire(rel, groups[g].part_id, SIFT_PART_COMPACT, ExclusiveLock, true);
		for (int g = 0; g < ng; g++)
			if (groups[g].compact_locked)
			{
				sift_part_lock_acquire(rel, groups[g].part_id, SIFT_PART_CHANGE, ExclusiveLock, false);
				groups[g].part_locked = true;
			}
		for (int g = 0; g < ng; g++)
		{
			SiftPartDesc *parts;
			int			np,
						k,
						r0 = nrel;

			if (!groups[g].part_locked)
				continue;
			if (!sift_manifest_find_entry(rel, groups[g].part_id, c[groups[g].slots[0]].key_lo, &entries[g]))
				continue;
			parts = sift_manifest_read_parts(rel, &entries[g], &np);
			k = swap_prepare(c, groups[g].slots, groups[g].n, parts, np, targets, upd + nupd, expect + nupd, rel_ext, &nrel);
			pfree(parts);
			if (k > 0)
				edits[nedits++] = (SiftManifestEdit) {.part_id = groups[g].part_id,.key_lo = entries[g].key_lo,.update_parts = upd + nupd,.expect_parts = expect + nupd,.nupdate = k,
				.release = rel_ext + r0,.nrelease = nrel - r0,.committed = committed};
			nupd += k;
		}
		if (nedits > 0)
		{
#ifdef SIFT_TESTING
			uint64		before = sift_owner_stats.retired;
#endif

			write_bins(rel, c, n, items, targets, guard);
			sift_manifest_commit_many(rel, edits, nedits);
			*committed = true;
			sift_uncommitted_guard_disarm(guard);
			SIFT_COMPACT_NOTE_PACK(nupd, nrel + sift_owner_stats.retired - before);
		}
	}
	PG_FINALLY();
	{
		for (int g = ng - 1; g >= 0; g--)
		{
			if (groups[g].part_locked)
				sift_part_lock_release(rel, groups[g].part_id, SIFT_PART_CHANGE, ExclusiveLock);
			if (groups[g].compact_locked)
				sift_part_lock_release(rel, groups[g].part_id, SIFT_PART_COMPACT, ExclusiveLock);
		}
	}
	PG_END_TRY();
	return nupd;
}

static int
pack_bins(Relation rel, const PackCand *c, int n)
{
	sift_phase_visit(sift_resource_id(col_pack_publish, pack_bins_visits, count));
	SiftPackItem items[SIFT_PACKED_MAX_SLOTS] = {0};
	int			swapped = 0;
	bool		from_packed = false;
	volatile bool split_locked = false;
	volatile bool committed = false;
	SiftUncommittedGuard *guard = palloc(sizeof(*guard));
	MemoryContext old_cx = CurrentMemoryContext;

	for (int i = 0; i < n; i++)
	{
		uint32		len;
		char	   *image = sift_part_inline_image(rel, &c[i].d, (uint32) c[i].part_id, &len);

		from_packed |= c[i].from != InvalidBlockNumber;
		items[i] = (SiftPackItem) {.part_gen = c[i].d.part_gen,.part_id = ((const SiftPartHeaderData *) image)->part_id,.image = image,.len = (uint16) len};
	}
	sift_manifest_require_owners(rel);
	sift_uncommitted_guard_init(guard, rel);
	PG_TRY();
	{
		if (from_packed)
			split_locked = ConditionalLockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ExclusiveLock);
		if (!from_packed || split_locked)
			swapped = swap_to_slots(rel, c, n, items, guard, &committed);
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		if (split_locked)
			UnlockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ExclusiveLock);
		sift_uncommitted_guard_finish(guard, committed);
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	if (split_locked)
		UnlockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ExclusiveLock);
	if (swapped == 0)
		sift_uncommitted_guard_abort_quiet(guard);
	return swapped;
}

static int
pack_batch(Relation rel, PackCand *cands, const PackBin *bins, int nbins)
{
	sift_phase_visit(sift_resource_id(col_pack_publish, pack_batch_visits, count));
	int			packed = 0;
	MemoryContext caller = CurrentMemoryContext;
	MemoryContext batch_cx = sift_mem_allocset_create(caller, "sift pack batch");
	const uint64 budget = sift_f2_step_budget();

	PG_TRY();
	{
		MemoryContext tmp = sift_mem_allocset_create(batch_cx, "sift pack bin");

		for (int b = 0, at = 0; b < nbins && !sift_maint_step_spent(budget);)
		{
			int			first = b, n = 0;

			while (b < nbins && n + bins[b].n <= SIFT_PACKED_MAX_SLOTS &&
				   bins[b].n >= SIFT_PACKED_MIN_BATCH && source_pages(cands + at + n, bins[b].n) >= 2)
				n += bins[b++].n;
			if (n > 0)
			{
				sift_maint_stage(SIFT_PHASE_PACK_TAILS, first, nbins);
				MemoryContextSwitchTo(tmp);
				packed += pack_bins(rel, cands + at, n);
				at += n;
				MemoryContextSwitchTo(caller);
				MemoryContextReset(tmp);
				sift_vacuum_delay_point();
				sift_f2_pace_pay();
			}
			else
				at += bins[b++].n;
		}
	}
	PG_FINALLY();
	{
		MemoryContextSwitchTo(caller);
		MemoryContextDelete(batch_cx);
	}
	PG_END_TRY();
	return packed;
}

int
sift_compact_pack_tails(Relation rel)
{
	int			n;
	PackCand   *cands;
	PackBin    *bins;
	int			nbins;
	volatile int packed = 0;

	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		if (sift_manifest_pack_due(rel))
		{
			cands = survey(rel, &n);
			if (n >= SIFT_PACKED_MIN_BATCH)
			{
				bins = palloc(n * sizeof(PackBin));
				nbins = assign_bins(cands, n, bins);
				packed = pack_batch(rel, cands, bins, nbins);
				pfree(bins);
			}
			pfree(cands);
		}
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	return packed;
}

void
sift_compact_rehome_packed(Relation rel, BlockNumber from, const Tail *t)
{
	MemoryContext caller = CurrentMemoryContext;
	MemoryContext batch_cx = sift_mem_allocset_create(caller, "sift packed rehome");

	PG_TRY();
	{
		MemoryContext scratch = sift_mem_allocset_create(batch_cx, "sift packed rehome bin");
		int			cap = 64,
					n = 0;
		PackCand   *cands = MemoryContextAlloc(batch_cx, cap * sizeof(PackCand));

		for (int i = 0; i < t->nlists; i++)
			for (int p = 0; p < t->lists[i].nparts; p++)
			{
				const SiftPartDesc *d = &t->lists[i].parts[p];

				if ((d->flags & SIFT_PART_FLAG_PACKED_SLOT) == 0 || d->header_blk < from)
					continue;
				MemoryContextSwitchTo(scratch);
				survey_part(rel, &t->lists[i].entry, d, &cands, &n, &cap);
				sift_tail_sample(t);
				MemoryContextSwitchTo(caller);
				MemoryContextReset(scratch);
			}
		PackBin    *bins = MemoryContextAlloc(batch_cx, Max(n, 1) * sizeof(PackBin));
		int			nbins = assign_bins(cands, n, bins);

		for (int b = 0, at = 0; b < nbins; at += bins[b++].n)
		{
			MemoryContextSwitchTo(scratch);
			if (pack_bins(rel, cands + at, bins[b].n) > 0)
				(void) sift_fsm_reclaim_exclusive(rel, true);
			sift_tail_sample(t);
			MemoryContextSwitchTo(caller);
			MemoryContextReset(scratch);
		}
		/* The last swap can leave its directory path above the cut until the old pages retire. */
		if (nbins && t->resume->directory_done && sift_fsm_meta_used_from(rel, from))
		{
			const SiftPartitionEntry *e = &t->lists[t->nlists - 1].entry;
			SiftManifestRead leaf = sift_manifest_read_leaf_from(rel, e->key_lo);

			if (leaf.path_hi >= from)
			{
				(void) sift_manifest_commit(rel, &(SiftManifestEdit) {.part_id = e->part_id,.key_lo = e->key_lo});
				(void) sift_fsm_reclaim_exclusive(rel, true);
			}
			pfree(leaf.entries);
		}
	}
	PG_FINALLY();
	{
		MemoryContextSwitchTo(caller);
		MemoryContextDelete(batch_cx);
	}
	PG_END_TRY();
}
