/*
 * col/delete.c - deleting rows by TID (col/delete.h).
 */
#include "core/host.h"

#include "miscadmin.h"
#include "storage/lmgr.h"

#include "col/f2/del/delete.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/del/slab.h"
#include "col/f2/part/idx.h"
#include "col/f2/vacuum/run.h"
#include "core/compat.h"
#include "core/hash.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/xid_cache.h"

/* An array of n of width bytes, as many as the deletes of a bulk delete or of the adoption of a compaction, which are more than one allocation holds */
static void *
del_array(Size n, Size width, int flags)
{
	return palloc_extended(Max(n, 1) * width, MCXT_ALLOC_HUGE | flags);
}

/* The rows that are dead already, in the stream of the vector of the part (a bulk delete) or in the vector in memory (a compaction), either may be NULL */
typedef struct DeadRows
{
	const SiftDvImage *img;
	const SiftDv *dv;
} DeadRows;

/* A row that is dead already is an older one whose address a later row took after a VACUUM: a delete of that address is for another row */
static bool
row_dead(const DeadRows *dead_rows, uint32 g, uint16 row)
{
	const SiftDvGran *dg;
	bool		dead = false;

	if (dead_rows->img != NULL)
		return sift_dv_image_dead(dead_rows->img, g, row);
	dg = dead_rows->dv ? sift_dv_granule(dead_rows->dv, g) : NULL;
	if (dg != NULL)
		(void) sift_dv_find(dg, row, &dead);
	return dead;
}

/* The marks of a part, grown as its rows are found in cx: a part that holds none of the targets allocates none */
typedef struct Marks
{
	SiftDvMark *v;
	int			n;
	int			cap;
	MemoryContext cx;
} Marks;

static void
marks_add(Marks *mk, SiftDvMark m)
{
	if (mk->n == mk->cap)
	{
		mk->cap = (int) Max(16, Min((int64) mk->cap * 2, INT_MAX));
		const Size bytes = mk->cap * sizeof(SiftDvMark);

		/* check-memory: allow one mark per target in the batch, which can include a long pending delete chain */
		mk->v = mk->v ? repalloc_huge(mk->v, bytes) : MemoryContextAllocHuge(mk->cx, bytes);
	}
	mk->v[mk->n++] = m;
}

/* The rows the deletes name by the address their row has now (an address change of the column delta chain): the row is where the chain puts it, whatever raw address the part holds */
static void
locate_remapped(const SiftPart *part, const SiftCdRemapMap *rm, const SiftPendDelRec *recs, int n, bool *done, Marks *mk, const DeadRows *dead_rows)
{
	for (int i = 0; i < n; i++)
	{
		const SiftCdRemap *m = done[i] ? NULL : sift_cd_remap_by_new(rm, recs[i].tid);

		CHECK_FOR_INTERRUPTS();
		if (m == NULL || m->part_gen != part->hdr.part_gen || row_dead(dead_rows, m->granule_id, m->row))
			continue;
		marks_add(mk, (SiftDvMark) {m->granule_id, m->row, recs[i].xmax, recs[i].cmax});
		done[i] = true;
	}
}

/* The targets by address, ties by their place in recs: what a granule or a part finds the ones in its range of addresses in */
typedef struct DelOrder
{
	const SiftPendDelRec *recs;
	uint32	   *ord;
	int			n;
} DelOrder;

static int
ord_cmp(const void *a, const void *b, void *arg)
{
	const SiftPendDelRec *recs = arg;
	uint32		x = *(const uint32 *) a,
				y = *(const uint32 *) b;

	if (recs[x].tid != recs[y].tid)
		return recs[x].tid < recs[y].tid ? -1 : 1;
	return x < y ? -1 : x > y;
}

static DelOrder
del_order(const SiftPendDelRec *recs, int n)
{
	DelOrder	o = {.recs = recs,.ord = del_array(n, sizeof(uint32), 0),.n = n};
	int			ordered;

	for (int i = 0; i < n; i++)
		o.ord[i] = i;
	for (ordered = 1; ordered < n && recs[ordered - 1].tid <= recs[ordered].tid; ordered++)
		;
	if (ordered < n)
		qsort_arg(o.ord, n, sizeof(uint32), ord_cmp, (void *) recs);
	return o;
}

/* The places in ord of the first target above lo, less one, and of the first above hi: the targets of [lo, hi] */
static void
ord_range(const DelOrder *o, uint64 lo, uint64 hi, int *from, int *to)
{
	int			a = 0,
				b = o->n;

	while (a < b)
	{
		int			mid = a + ((b - a) >> 1);

		if (o->recs[o->ord[mid]].tid < lo)
			a = mid + 1;
		else
			b = mid;
	}
	*from = a;
	b = o->n;
	while (a < b)
	{
		int			mid = a + ((b - a) >> 1);

		if (o->recs[o->ord[mid]].tid <= hi)
			a = mid + 1;
		else
			b = mid;
	}
	*to = a;
}

typedef struct CandSet
{
	DelOrder	order;
	uint32	   *slots;
	size_t		mask;
	uint64		bloom;
} CandSet;

static size_t
cand_slot(const CandSet *cs, uint64 tid)
{
	const DelOrder *o = &cs->order;
	size_t		h = sift_fmix64(tid) & cs->mask;

	while (cs->slots[h] != 0 && o->recs[o->ord[cs->slots[h] - 1]].tid != tid)
		h = (h + 1) & cs->mask;
	return h;
}

static CandSet
cand_set(const SiftPendDelRec *recs, int n)
{
	size_t		size = pg_nextpower2_64(2 * (uint64) Max(n, 1));
	CandSet		cs = {.order = del_order(recs, n),.slots = del_array(size, sizeof(uint32), MCXT_ALLOC_ZERO),.mask = size - 1};

	for (int i = 0; i < n; i++)
	{
		uint64		tid = recs[cs.order.ord[i]].tid;
		size_t		h = cand_slot(&cs, tid);

		if (cs.slots[h] == 0)
			cs.slots[h] = i + 1;
		cs.bloom |= sift_tid_block_bit(tid);
	}
	return cs;
}

typedef struct DelHit
{
	uint32		target;
	uint16		row;
} DelHit;

static int
by_target_cmp(const void *a, const void *b)
{
	uint32		x = ((const DelHit *) a)->target,
				y = ((const DelHit *) b)->target;

	return x < y ? -1 : x > y;
}

static void
mark_granule(const SiftPart *part, uint32 g, const uint64 *tids, int nrows, const CandSet *cs, bool *done, Marks *mk, const DeadRows *dead_rows,
			 const SiftCdRemapMap *rm, DelHit *hits)
{
	const DelOrder *o = &cs->order;
	int			nhits = 0;

	for (int r = 0; r < nrows; r++)
	{
		uint32		first = cs->slots[cand_slot(cs, tids[r])];

		if (first == 0 || (rm != NULL && sift_cd_remap_supersedes(rm, part->hdr.part_gen, g, r, tids[r])) || row_dead(dead_rows, g, r))
			continue;
		for (int c = first - 1; c < o->n && o->recs[o->ord[c]].tid == tids[r]; c++)
		{
			uint32		i = o->ord[c];

			if (done[i])
				continue;
			done[i] = true;
			hits[nhits++] = (DelHit) {i, r};
			break;
		}
	}
	qsort(hits, nhits, sizeof(*hits), by_target_cmp);
	for (int h = 0; h < nhits; h++)
	{
		const SiftPendDelRec *rec = &o->recs[hits[h].target];

		marks_add(mk, (SiftDvMark) {g, hits[h].row, rec->xmax, rec->cmax});
	}
}

static void
locate_ordered(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, const CandSet *cs, bool *done, int remaining, Marks *mk,
			   const DeadRows *dead_rows, const SiftCdRemapMap *rm)
{
	const DelOrder *o = &cs->order;
	uint64		len;
	const SiftTidIndexEntry *tix = sift_part_read_section(rel, part, SEC_TID_INDEX, &len);
	DelHit	   *hits = NULL;
	int			cap = 0;

	if (rm != NULL)
		locate_remapped(part, rm, o->recs, o->n, done, mk, dead_rows);
	if (tix == NULL || len != (uint64) part->hdr.ngranules * sizeof(*tix))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The part has no usable TID index.");
	for (uint32 g = 0; g < part->hdr.ngranules && mk->n < remaining; g++)
	{
		int			from,
					to;
		uint64	   *tids;

		CHECK_FOR_INTERRUPTS();
		if ((tix[g].blk_bloom & cs->bloom) == 0)
			continue;
		ord_range(o, tix[g].tid_min, tix[g].tid_max, &from, &to);
		if (from == to)
			continue;
		if (dir[g].nrows > cap)
		{
			cap = dir[g].nrows;
			hits = hits ? repalloc(hits, cap * sizeof(*hits)) : palloc(cap * sizeof(*hits));
		}
		tids = sift_part_read_tids(rel, part, dir, g);
		mark_granule(part, g, tids, dir[g].nrows, cs, done, mk, dead_rows, rm, hits);
		pfree(tids);
	}
	if (hits != NULL)
		pfree(hits);
}

/* Marks the rows of the part that the unresolved TIDs name; the TIDs it marked are set in done. rm: the address changes of the partition's column delta chain, NULL when it has none */
int
sift_del_locate(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, const SiftPendDelRec *recs, int n, bool *done, SiftDvMark **marks, const SiftDv *base, const SiftCdRemapMap *rm)
{
	CandSet		cs = cand_set(recs, n);
	Marks		mk = {.cx = CurrentMemoryContext};
	const DeadRows dead_rows = {.dv = base};
	int			remaining = 0;

	for (int i = 0; i < n; i++)
		remaining += !done[i];
	locate_ordered(rel, part, dir, &cs, done, remaining, &mk, &dead_rows, rm);
	pfree(cs.slots);
	pfree(cs.order.ord);
	*marks = mk.v;
	return mk.n;
}

/* Whether a target not yet found has an address of the envelope of the part */
static bool
part_may_hold(const DelOrder *o, const SiftPartDesc *d, const bool *done)
{
	int			from,
				to;

	if (d->tid_max == 0)
		return true;
	ord_range(o, d->tid_min, d->tid_max, &from, &to);
	for (int j = from; j < to; j++)
		if (!done[o->ord[j]])
			return true;
	return false;
}

static uint16 *
granule_rows(const SiftGranuleDesc *dir, uint32 ng)
{
	uint16	   *rows = palloc(Max(ng, 1) * sizeof(uint16));

	for (uint32 g = 0; g < ng; g++)
		rows[g] = dir[g].nrows;
	return rows;
}

static int
mark_cmp(const void *a, const void *b)
{
	const SiftDvMark *x = a,
			   *y = b;

	if (x->granule != y->granule)
		return x->granule < y->granule ? -1 : 1;
	return (int) x->row - (int) y->row;
}

/* The marks, ascending, as the chunks of a delta, a granule in as many chunks as SIFT_DV_DELTA_MAX_MARKS asks: rows is the array they point into */
static int
delta_grans(SiftDvMark *marks, int nm, SiftDvDeltaGran *gran, uint16 *rows)
{
	int			ng = 0;

	qsort(marks, nm, sizeof(SiftDvMark), mark_cmp);
	for (int i = 0; i < nm; i++)
	{
		rows[i] = marks[i].row;
		if (i == 0 || marks[i].granule != marks[i - 1].granule || gran[ng - 1].nrows == SIFT_DV_DELTA_MAX_MARKS)
			gran[ng++] = (SiftDvDeltaGran) {.granule_id = marks[i].granule,.rows = rows + i};
		gran[ng - 1].nrows++;
	}
	return ng;
}

static bool
one_deleter(const SiftPendDelRec *recs, int n)
{
	for (int i = 1; i < n; i++)
		if (recs[i].xmax != recs[0].xmax || recs[i].cmax != recs[0].cmax)
			return false;
	return n > 0;
}

static bool
append_delta(Relation rel, uint32 part_id, SiftPartDesc *desc, Marks *mk, uint32 ngrans, const SiftPendDelRec *rec)
{
	SiftDvDeltaGran *gran;
	uint16	   *rows;
	SiftDvDeltaPart delta;
	bool		taken;

	if (mk->n > (int) (SIFT_PAGE_PAYLOAD / sizeof(uint16)))
		return false;
	gran = palloc(Min(ngrans + mk->n / SIFT_DV_DELTA_MAX_MARKS + 1, mk->n) * sizeof(*gran));
	rows = del_array(mk->n, sizeof(*rows), 0);
	delta = (SiftDvDeltaPart) {.desc = desc,.gran = gran,.ngran = delta_grans(mk->v, mk->n, gran, rows)};
	sift_dv_append_delta_batch(rel, part_id, &delta, 1, rec->xmax, rec->cmax, &taken);
	return taken;
}

/* An index that CREATE INDEX CONCURRENTLY has not made valid yet is still given the rows the heap showed its validation: a delete that names a row it has not inserted is kept for it, not dropped as the delete of a row compacted away */
static bool
index_unbuilt(Relation rel)
{
	return rel->rd_rel->relkind == RELKIND_INDEX && !rel->rd_index->indisvalid;
}

/* A record whose deleter aborted deletes nothing: it goes, so that a later delete of the same row is the one that marks it */
static int
drop_aborted(SiftPendDelRec *recs, int n)
{
	SiftXidHorizonCache hc;
	int			out = 0;

	sift_xid_horizon_init(&hc, InvalidFullTransactionId);
	for (int i = 0; i < n; i++)
		if (!TransactionIdIsNormal(recs[i].xmax) || sift_xid_horizon_status(&hc, recs[i].xmax) != SIFT_H_ABORTED)
			recs[out++] = recs[i];
	return out;
}

/*
 * The deletes whose row no part holds that wait in the pending buffer, in *out: those of an index CREATE INDEX CONCURRENTLY has not made valid yet, which is still given rows, and those whose
 * deleter is running, whose row is in a part its writer has not published yet. The others have nothing left to do: their row was compacted away with its part, or its inserter aborted
 */
static int
unresolved_waiting(Relation rel, const SiftPendDelRec *recs, int n, const bool *done, SiftPendDelRec **out)
{
	const bool	unbuilt = index_unbuilt(rel);
	SiftXidHorizonCache hc;
	int			nun = 0,
				k = 0;

	for (int i = 0; i < n; i++)
		nun += !done[i];
	if (nun == 0)
		return 0;
	sift_xid_horizon_init(&hc, InvalidFullTransactionId);
	*out = del_array(nun, sizeof(SiftPendDelRec), 0);
	for (int i = 0; i < n; i++)
		if (!done[i] && (unbuilt || (TransactionIdIsNormal(recs[i].xmax) && sift_xid_horizon_status(&hc, recs[i].xmax) == SIFT_H_RUNNING)))
			(*out)[k++] = recs[i];
	return k;
}

static int
del_bulk(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPendDelRec *recs_in, int n_in, bool fold, const SiftPartSpec *spec, SiftMemTracker *mem)
{
	SiftManifestRead mr;
	SiftPartitionEntry entry;
	SiftPartDesc *parts;
	int			nparts,
				n = n_in,
				nupdated = 0,
				nrel = 0,
				npend = 0,
				npend_pages = 0,
				nsettled_pages = 0,
				nkeep,
				nsettle,
				npin,
				nin_recs,
				nwaiting,
				resolved = 0;
	BlockNumber settled = InvalidBlockNumber;
	SiftPendDelRec *recs,
			   *keep,
			   *waiting = NULL,
			   *pend = NULL;
	BlockNumber *pend_pages = NULL,
			   *settled_pages = NULL;
	bool	   *done;
	bool		one_xid;
	CandSet		cs;
	SiftU64Set	remapped;
	int			remaining = 0;
	uint64		gen = 0;
	SiftCdRemapMap *rm;
	SiftPartDesc *updated;
	SiftExtent *rel_ext;
	SiftManifestEdit e = {.part_id = part_id,.key_lo = key_lo};
	MemoryContext part_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift del bulk part");

	entry = *sift_manifest_lock_part(rel, &part_id, &key_lo, &mr);
	e.part_id = part_id;
	e.key_lo = key_lo;
	if (fold && entry.pend_del_blk != InvalidBlockNumber)
		pend = sift_pend_del_read_unsettled(rel, part_id, entry.pend_del_blk, &settled, &npend, &pend_pages, &npend_pages, &settled_pages, &nsettled_pages);
	if ((int64) n_in + npend >= INT_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift: a bulk delete of %d rows meets %d pending deletes, more than %d", n_in, npend, INT_MAX - 1),
						errhint("Delete the rows in smaller batches.")));
	recs = del_array((Size) n_in + npend, sizeof(SiftPendDelRec), 0);
	if (npend > 0)
		memcpy(recs, pend, npend * sizeof(SiftPendDelRec));
	if (n_in > 0)
		memcpy(recs + npend, recs_in, n_in * sizeof(SiftPendDelRec));
	n = drop_aborted(recs, sift_pend_del_unpair(recs, npend + n_in, 0, &keep, &nkeep));
	nsettle = fold ? nkeep : 0;
	npin = sift_pend_del_settleable(rel, part_id, pend_pages, fold && nsettled_pages == 0 ? npend_pages : 0, &nin_recs);
	done = del_array(n, sizeof(bool), MCXT_ALLOC_ZERO);
	if (entry.l0_slab_blk != InvalidBlockNumber)
	{
		int			absorbed = sift_del_slab_flush(rel, part_id, key_lo, spec, entry.l0_slab_blk, recs, n, done);

		if (absorbed >= 0)
		{
			resolved += absorbed;
			mr = sift_manifest_read_range(rel, key_lo, NULL);
			entry = mr.entries[0];
		}
	}
	rm = sift_cdi_remap_load(rel, &entry);
	parts = sift_manifest_read_parts(rel, &entry, &nparts);
	cs = cand_set(recs, n);
	one_xid = one_deleter(recs, n);
	updated = palloc(Max(nparts, 1) * sizeof(*updated));
	rel_ext = palloc((nparts + npend_pages + nsettled_pages + 1) * sizeof(*rel_ext));
	sift_u64_set_init(&remapped, rm != NULL ? rm->n : 0);
	for (int i = 0; rm != NULL && i < rm->n; i++)
		sift_u64_set_add(&remapped, rm->slot[i].part_gen);
	for (int i = 0; i < n; i++)
		remaining += !done[i];
	for (int p = 0; p < nparts && remaining > 0; p++)
	{
		MemoryContext outer;
		SiftPartDesc *d = &parts[p];
		SiftPart   *part;
		SiftGranuleDesc *dir;
		Marks		mk = {.cx = part_cx};
		DeadRows	dead_rows = {0};
		uint16	   *grows;
		bool		unaborted = false;

		CHECK_FOR_INTERRUPTS();
		if (!sift_u64_set_has(&remapped, d->part_gen) && !part_may_hold(&cs.order, d, done))
			continue;
		outer = MemoryContextSwitchTo(part_cx);
		part = sift_part_open_desc(rel, d, (uint32) part_id);
		dir = sift_part_granule_dir(rel, part);
		grows = granule_rows(dir, part->hdr.ngranules);
		if (d->dv_blk != InvalidBlockNumber)
			dead_rows.img = sift_dv_image_read(rel, d, grows, &unaborted);
		locate_ordered(rel, part, dir, &cs, done, remaining, &mk, &dead_rows, rm);
		if (mk.n > 0 && one_xid && !unaborted && sift_dvd_part_takes(d) && append_delta(rel, (uint32) part_id, d, &mk, part->hdr.ngranules, recs))
		{
			const uint32 flags = SIFT_PART_FLAG_DV_TAIL_KNOWN | SIFT_PART_FLAG_HAS_DELTA_TAIL;

			if ((d->flags & flags) != flags)
			{
				updated[nupdated] = *d;
				updated[nupdated++].flags |= flags;
			}
		}
		else if (mk.n > 0)
		{
			SiftDvStream stream;
			SiftPartDesc *out = &updated[nupdated++];

			if (gen == 0)
				gen = sift_manifest_new_gen(rel, nparts - p);
			stream.dv_gen = gen++;
			stream.bytes = sift_dv_image_merge(dead_rows.img, mk.v, mk.n, d->part_gen, stream.dv_gen, part->hdr.ngranules, grows, &stream.len);
			*out = *d;
			sift_dv_write_streams(rel, (uint32) part_id, &stream, &out, 1);
			if (d->dv_blk != InvalidBlockNumber)
				rel_ext[nrel++] = (SiftExtent) {d->dv_blk, d->dv_nblocks};
		}
		resolved += mk.n;
		remaining -= mk.n;
		MemoryContextSwitchTo(outer);
		(void) sift_mem_used(mem);
		MemoryContextReset(part_cx);
	}
	MemoryContextDelete(part_cx);
	sift_u64_set_free(&remapped);
	sift_cd_remap_free(rm);
	nwaiting = unresolved_waiting(rel, recs, n, done, &waiting);
	for (int i = npin; i < npend_pages; i++)
		rel_ext[nrel++] = (SiftExtent) {pend_pages[i], 1};
	for (int i = 0; i < nsettled_pages; i++)
		rel_ext[nrel++] = (SiftExtent) {settled_pages[i], 1};
	e.update_parts = updated;
	e.nupdate = nupdated;
	e.new_pend_del_blk = fold ? sift_pend_del_settle(rel, part_id, npin > 0 ? pend_pages[npin - 1] : settled, keep + nin_recs, nsettle - nin_recs) : InvalidBlockNumber;
	e.set_pend_del = fold && e.new_pend_del_blk != entry.pend_del_blk;
	e.release = rel_ext;
	e.nrelease = nrel;
	if (e.nupdate > 0 || e.set_pend_del)
		sift_manifest_commit(rel, &e);
	sift_pend_del_settle_pages(rel, part_id, pend_pages, npin);
	if (nkeep > nsettle)
		(void) sift_pend_del_append(rel, part_id, key_lo, keep + nsettle, nkeep - nsettle);
	if (nwaiting > 0)
		(void) sift_pend_del_append(rel, part_id, key_lo, waiting, nwaiting);
	(void) sift_mem_used(mem);
	UnlockPage(rel, SIFT_PART_LOCK_BLKNO(part_id), ExclusiveLock);
	return resolved;
}

/* The rows are located and the vectors made in a context of their own, under the maintenance budget: what a flush of a bulk delete allocates is gone with it, whatever context the caller is in */
int
sift_del_bulk(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPendDelRec *recs_in, int n_in, bool fold, const SiftPartSpec *spec)
{
	SiftMemTracker mem;
	MemoryContext old;
	int			resolved;

	if (n_in == 0)
	{
		SiftPartitionEntry entry;

		if (sift_manifest_find_entry(rel, part_id, key_lo, &entry) && entry.pend_del_blk == InvalidBlockNumber)
			return 0;
	}
	sift_mem_init(&mem, "f2_bulkdelete", CurrentMemoryContext, true, SIFT_BUDGET_MAINT_MEM, 1, 1);
	old = MemoryContextSwitchTo(mem.root_cx);
	resolved = del_bulk(rel, part_id, key_lo, recs_in, n_in, fold, spec, &mem);
	MemoryContextSwitchTo(old);
	sift_mem_end(&mem);
	return resolved;
}

/* The deletes of a partition may have left the rows of a part dead enough to rewrite: the maintenance is asked for it (a long chain or a slab of its own are asked for where they grow) */
static void
note_dead(Relation rel, uint64 part_id, const uint8 *key_lo)
{
	SiftPartitionEntry e;

	if (sift_manifest_find_entry(rel, part_id, key_lo, &e))
		sift_f2_maint_note_parts(rel, &e, 1, NULL, NULL);
}

/* The records do not fit the pages of the chain, and a page for them is the one that makes it SIFT_PEND_DEL_FOLD_PAGES long */
static bool
fills_last_page(Relation rel, uint64 part_id, const uint8 *key_lo, int n)
{
	SiftPartitionEntry e;
	SiftChainStamp st;

	if (!sift_manifest_find_entry(rel, part_id, key_lo, &e) || e.pend_del_blk == InvalidBlockNumber)
		return false;
	st = sift_pend_del_stamp(rel, part_id, e.pend_del_blk, SIFT_PD_CHAIN_UNSETTLED);
	return st.pages + 1 >= SIFT_PEND_DEL_FOLD_PAGES && st.count + n > (uint64) st.pages * SIFT_PEND_DEL_CAP;
}

/*
 * A buffer of pending deletes that has SIFT_PEND_DEL_FOLD_PAGES pages is folded by the maintenance when it is there, not by the statement that filled it; a statement folds it itself when the queue
 * is not there or the buffer has grown to four times that. A statement that folds the buffer anyway does not write the page that makes it long enough first: the records go into the fold.
 */
void
sift_del_route(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPendDelRec *recs, int n, const SiftPartSpec *spec)
{
	if (n >= SIFT_BULK_DEL_MIN || (!sift_maint_here_available() && fills_last_page(rel, part_id, key_lo, n) && sift_pend_del_foldable(rel, part_id, key_lo)))
		(void) sift_del_bulk(rel, part_id, key_lo, recs, n, true, spec);
	else
	{
		int			pages = sift_pend_del_append(rel, part_id, key_lo, recs, n);
		bool		forced = pages >= 4 * SIFT_PEND_DEL_FOLD_PAGES;

		if ((forced || (pages >= SIFT_PEND_DEL_FOLD_PAGES && sift_pend_del_foldable(rel, part_id, key_lo))) &&
			(forced || !sift_f2_maint_request(rel, SIFT_MK_PEND_DEL_FOLD, part_id)))
			(void) sift_del_bulk(rel, part_id, key_lo, NULL, 0, true, spec);
	}
	note_dead(rel, part_id, key_lo);
}
