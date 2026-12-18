/*
 * col/delete.c - deleting rows by TID (col/delete.h).
 */
#include "core/derived.h"
#include "core/host.h"

#include "miscadmin.h"
#include "storage/lmgr.h"

#include "col/f2/del/delete.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/del/slab.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/part/idx.h"
#include "col/f2/tid/hash.h"
#include "col/f2/vacuum/run.h"
#include "core/compat.h"
#include "core/errctx.h"
#include "core/f2/fsm/release_guard.h"
#include "core/f2/gate.h"
#include "core/hash.h"
#include "core/horizon.h"
#include "core/limits.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/part_lock.h"
#include "core/visibility/visibility.h"
#include "core/xid_cache.h"

/* An array of n of width bytes, as many as the deletes of a bulk delete or of the adoption of a compaction, which are more than one allocation holds */
static void *
del_array(Size n, Size width, int flags) { return palloc_extended(Max(n, 1) * width, MCXT_ALLOC_HUGE | flags); }

/* A row that is dead already is an older one whose address a later row took after a VACUUM: a delete of that address is for another row */
static bool
row_dead(const SiftDvImage *dead_rows, uint32 g, uint16 row)
{
	return dead_rows != NULL && sift_dv_image_dead(dead_rows, g, row);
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
locate_remapped(const SiftPart *part, const SiftCdRemapMap *rm, const SiftPendDelRec *recs, int n, bool *done, Marks *mk, const SiftDvImage *dead_rows)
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
mark_granule(const SiftPart *part, uint32 g, const uint64 *tids, int nrows, const CandSet *cs, bool *done, Marks *mk, const SiftDvImage *dead_rows,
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

typedef struct HashProbeTarget
{
	uint32		bucket;
	int			ord_idx;
} HashProbeTarget;

static int
by_bucket_cmp(const void *a, const void *b)
{
	const HashProbeTarget *x = a,
			   *y = b;

	if (x->bucket != y->bucket)
		return x->bucket < y->bucket ? -1 : 1;
	return x->ord_idx < y->ord_idx ? -1 : (x->ord_idx > y->ord_idx);
}

typedef struct HashMatchHit
{
	uint32		granule;
	uint32		target;
	uint16		row;
} HashMatchHit;

static int
by_gran_target_cmp(const void *a, const void *b)
{
	const HashMatchHit *x = a,
			   *y = b;

	if (x->granule != y->granule)
		return x->granule < y->granule ? -1 : 1;
	return x->target < y->target ? -1 : (x->target > y->target);
}

typedef struct HashMatchCtx
{
	const SiftPart *part;
	const DelOrder *o;
	const SiftDvImage *dead_rows;
	const SiftCdRemapMap *rm;
	bool	   *done;
	int			cur_ord;
	uint64		cur_tid;
	HashMatchHit *hits;
	int			nhits;
	int			cap;
} HashMatchCtx;

static void
hash_match_cb(void *arg, uint32 g, uint16 row)
{
	HashMatchCtx *ctx = arg;
	const DelOrder *o = ctx->o;
	if ((ctx->rm != NULL && sift_cd_remap_supersedes(ctx->rm, ctx->part->hdr.part_gen, g, row, ctx->cur_tid)) ||
		row_dead(ctx->dead_rows, g, row))
		return;
	for (int c = ctx->cur_ord; c < o->n && o->recs[o->ord[c]].tid == ctx->cur_tid; c++)
	{
		uint32		i = o->ord[c];
		if (ctx->done[i])
			continue;
		ctx->done[i] = true;
		if (ctx->nhits < ctx->cap)
			ctx->hits[ctx->nhits++] = (HashMatchHit) {g, i, row};
		break;
	}
}

/* Sparse bulk-delete probe via SEC_TID_HASH in bucket order without scanning every granule's _tid chunk. */
static bool
locate_via_tid_hash(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, const CandSet *cs, bool *done,
					int remaining, Marks *mk, const SiftDvImage *dead_rows, const SiftCdRemapMap *rm)
{
	const SiftSecDirEntry *se;
	const DelOrder *o = &cs->order;
	SiftTidHashHdr hdr;
	HashProbeTarget *targets;
	int			nt = 0;
	SiftTidHashProbe probe = {0};
	HashMatchCtx ctx = {.part = part,.o = o,.dead_rows = dead_rows,.rm = rm,.done = done,.cap = remaining};
	if (remaining <= 0 || part->hdr.nrows < SIFT_TID_HASH_MIN_ROWS ||
		(uint64) remaining * 32 >= part->hdr.nrows)
		return false;
	se = sift_part_section(part, SEC_TID_HASH);
	if (se == NULL || se->len < sizeof(hdr))
		return false;
	sift_part_read_section_bytes(rel, part, se, 0, sizeof(hdr), &hdr);
	if (hdr.magic != SIFT_TID_HASH_MAGIC || hdr.nrows != part->hdr.nrows || hdr.log2_buckets == 0 || hdr.log2_buckets > 30)
		return false;
	targets = del_array(Max(remaining, 1), sizeof(HashProbeTarget), 0);
	ctx.hits = del_array(Max(remaining, 1), sizeof(HashMatchHit), 0);
	for (int k = 0; k < o->n;)
	{
		uint64		tid = o->recs[o->ord[k]].tid;
		int			first_unresolved = -1;
		while (k < o->n && o->recs[o->ord[k]].tid == tid)
		{
			if (!done[o->ord[k]] && first_unresolved < 0)
				first_unresolved = k;
			k++;
		}
		if (first_unresolved >= 0)
			targets[nt++] = (HashProbeTarget) {sift_tid_hash_bucket(tid, hdr.log2_buckets), first_unresolved};
	}
	if (nt == 0)
	{
		pfree(ctx.hits);
		pfree(targets);
		return true;
	}
	qsort(targets, nt, sizeof(*targets), by_bucket_cmp);
	probe.hdr = hdr;
	probe.granule = UINT32_MAX;
	for (int i = 0; i < nt; i++)
	{
		CHECK_FOR_INTERRUPTS();
		ctx.cur_ord = targets[i].ord_idx;
		ctx.cur_tid = o->recs[o->ord[ctx.cur_ord]].tid;
		sift_tid_hash_probe(rel, part, dir, part->hdr.nrows, ctx.cur_tid, &probe, hash_match_cb, &ctx);
	}
	if (probe.tids != NULL)
		pfree(probe.tids);
	pfree(targets);
	if (ctx.nhits > 1)
		qsort(ctx.hits, ctx.nhits, sizeof(*ctx.hits), by_gran_target_cmp);
	for (int h = 0; h < ctx.nhits; h++)
	{
		const SiftPendDelRec *rec = &o->recs[ctx.hits[h].target];
		marks_add(mk, (SiftDvMark) {ctx.hits[h].granule, ctx.hits[h].row, rec->xmax, rec->cmax});
	}
	if (ctx.hits != NULL)
		pfree(ctx.hits);
	return true;
}

static void
locate_ordered(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, const CandSet *cs, bool *done, int remaining, Marks *mk,
			   const SiftDvImage *dead_rows, const SiftCdRemapMap *rm)
{
	const DelOrder *o = &cs->order;
	uint64		len;
	const SiftTidIndexEntry *tix;
	DelHit	   *hits = NULL;
	int			cap = 0;
	if (rm != NULL)
		locate_remapped(part, rm, o->recs, o->n, done, mk, dead_rows);
	if (locate_via_tid_hash(rel, part, dir, cs, done, remaining - mk->n, mk, dead_rows, rm))
		return;
	tix = sift_part_read_section(rel, part, SEC_TID_INDEX, &len);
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
sift_del_locate(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, const SiftPendDelRec *recs, int n, bool *done, SiftDvMark **marks, const SiftDvImage *base, const SiftCdRemapMap *rm)
{
	CandSet		cs = cand_set(recs, n);
	Marks		mk = {.cx = CurrentMemoryContext};
	int			remaining = 0;
	for (int i = 0; i < n; i++)
		remaining += !done[i];
	locate_ordered(rel, part, dir, &cs, done, remaining, &mk, base, rm);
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

/* An index that CREATE INDEX CONCURRENTLY has not made valid yet is still given the rows the heap showed its validation: a delete that names a row it has not inserted is kept for it, not dropped as the delete of a row compacted away */
/* The records whose deleter aborted go: they delete nothing, and a later delete of the same row is the one that marks it. Which deleters of the others run is noted in running before the index is read: the read does not see where a running deleter's own update moved its row (a column delta remap), and a deleter that commits during the read still waits for the next fold */
static int
drop_aborted(SiftPendDelRec *recs, int n, bool **running)
{
	SiftXidHorizonCache hc;
	int			out = 0;

	*running = del_array(n, sizeof(bool), 0);
	sift_xid_horizon_init(&hc, InvalidFullTransactionId);
	for (int i = 0; i < n; i++)
	{
		SiftHorizonStatus st = TransactionIdIsNormal(recs[i].xmax) ? sift_xid_horizon_status(&hc, recs[i].xmax) : SIFT_H_COMMITTED_OLD;

		if (st != SIFT_H_ABORTED) { (*running)[out] = st == SIFT_H_RUNNING; recs[out++] = recs[i]; }
	}
	return out;
}

/*
 * The deletes whose row no part holds that wait in the pending buffer, in *out: those of an index CREATE INDEX CONCURRENTLY has not made valid yet, which is still given rows, and those whose
 * deleter ran when the index was read, whose row is in a part its writer has not published yet. The others have nothing left to do: their row was compacted away with its part, or its inserter aborted
 */
static int
unresolved_waiting(const SiftPendDelRec *recs, int n, const bool *done, const bool *running, uint16 wait, bool budget_spent, SiftPendDelRec **out)
{
	bool		keep_all = budget_spent || (wait & (SIFT_PEND_DEL_WAIT_INDEX | SIFT_PEND_DEL_WAIT_SLAB)) != 0;
	int			nun = 0,
				k = 0;

	for (int i = 0; i < n; i++)
		nun += !done[i];
	if (nun == 0)
		return 0;
	*out = del_array(nun, sizeof(SiftPendDelRec), 0);
	for (int i = 0; i < n; i++)
		if (!done[i] && (keep_all || running[i]))
			(*out)[k++] = recs[i];
	return k;
}

typedef struct LockfreePartWork
{
	SiftPartDesc out;
	SiftDvAppend *append;
	uint32		orig_stream_len;
	int			marks;
} LockfreePartWork;

static void
write_merged_dv(Relation rel, uint32 part_id, const SiftPartDesc *d, const SiftDvImage *img, const Marks *mk, uint32 ngranules, const uint16 *grows,
				uint64 *gen, uint64 *gen_end, uint64 nwant, SiftUncommittedGuard *guard, SiftPartDesc *outp)
{
	SiftDvStream stream;
	if (*gen == *gen_end)
	{
		*gen = sift_manifest_new_gen(rel, nwant);
		*gen_end = *gen + nwant;
	}
	stream.dv_gen = (*gen)++;
	stream.bytes = sift_dv_image_merge(img, mk->v, mk->n, d->part_gen, stream.dv_gen, ngranules, grows, &stream.len);
	*outp = *d;
	outp->dv_blk = InvalidBlockNumber;
	sift_dv_write_streams(rel, part_id, &stream, &outp, 1, guard);
}

typedef struct LockfreeHold
{
	bool		reading, part_locked;
	BlockNumber settled, pend_head, pend_base, *settled_pages;
	int			nsettled_pages;
} LockfreeHold;

typedef struct LockfreeView
{
	SiftPartitionEntry entry;
	SiftPartTailView tv;
	SiftPartDesc *parts;
	SiftCdRemapMap *rm;
	uint64		cd_appends;
	SiftPendDelRec *pend, *recs, *keep;
	BlockNumber *pend_pages, settled;
	SiftPendDelSnap snap;
	bool	   *running, fold_pd, nothing_to_do;
	int			nparts, npend, npend_pages, n, nkeep;
} LockfreeView;

static void
locate_part(Relation rel, uint32 part_id, const SiftPartDesc *d, const CandSet *cs, bool *done, int remaining,
			const SiftCdRemapMap *rm, Marks *mk, const SiftDvImage **dead_rows, uint32 *ngranules, uint16 **grows, bool *unaborted)
{
	SiftPart   *part = sift_part_open_desc(rel, d, part_id);
	SiftGranuleDesc *dir = sift_part_granule_dir(rel, part);

	*ngranules = part->hdr.ngranules;
	*grows = granule_rows(dir, *ngranules);
	*dead_rows = d->dv_blk != InvalidBlockNumber ? sift_dv_image_read(rel, d, *grows, unaborted) : NULL;
	locate_ordered(rel, part, dir, cs, done, remaining, mk, *dead_rows, rm);
}

static void
apply_dv_delta(Relation rel, const SiftPartDesc *d, SiftDvAppend *append, SiftPartDesc *updated, int *nupdated)
{
	const uint32 sflags = SIFT_PART_DESC_DV_TAIL_KNOWN | SIFT_PART_DESC_HAS_DELTA_TAIL;

	sift_dv_write_delta(rel, d, append);
	if ((d->section_flags & sflags) != sflags || (d->section_flags & SIFT_PART_DESC_DV_META) != 0)
	{
		updated[*nupdated] = *d;
		updated[(*nupdated)++].section_flags = (d->section_flags & ~SIFT_PART_DESC_DV_META) | sflags;
	}
}

static void
stage_fold_pend(Relation rel, uint64 part_id, const SiftPartTailView *tv, SiftManifestEdit *e, BlockNumber pend_base,
				const SiftPendDelRec *keep, int nsettle, int nin_recs, const SiftPendDelRec *waiting, int nwaiting, uint16 wait,
				const SiftPendDelRec *suffix, int nsuffix, uint16 suffix_wait, BlockNumber volatile *v_pend_head)
{
	e->new_pend_del_blk = sift_pend_del_settle(rel, part_id, pend_base, keep + nin_recs, nsettle - nin_recs);
	*v_pend_head = e->new_pend_del_blk;
	if (nwaiting > 0) *v_pend_head = e->new_pend_del_blk = sift_pend_del_chain(rel, part_id, e->new_pend_del_blk, waiting, nwaiting, wait);
	if (nsuffix > 0) *v_pend_head = e->new_pend_del_blk = sift_pend_del_chain(rel, part_id, e->new_pend_del_blk, suffix, nsuffix, suffix_wait);
	e->set_pend_del = e->new_pend_del_blk != tv->pd_head;
	if (e->set_pend_del && e->new_pend_del_blk != InvalidBlockNumber)
	{
		SiftChainStamp pst = sift_pend_del_stamp(rel, part_id, e->new_pend_del_blk, SIFT_PD_CHAIN_ALL);
		e->new_pend_del_pages = pst.pages; e->new_pend_del_recs = pst.count;
	}
}

static bool
del_entry_tail(Relation rel, uint64 part_id, const uint8 *key_lo, SiftPartitionEntry *e, SiftPartTailView *tv)
{
	if (!sift_manifest_find_entry(rel, part_id, key_lo, e)) return false;
	sift_part_tail_read(rel, e, tv);
	return true;
}

static int
combine_recs(const SiftPendDelRec *pend, int npend, const SiftPendDelRec *recs_in, int n_in,
			 SiftPendDelRec **recs, SiftPendDelRec **keep, int *nkeep, bool **running)
{
	if ((int64) n_in + npend >= INT_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift: a bulk delete of %d rows meets %d pending deletes, more than %d", n_in, npend, INT_MAX - 1), errhint("Delete the rows in smaller batches.")));
	*recs = del_array((Size) n_in + npend, sizeof(SiftPendDelRec), 0);
	if (npend > 0) memcpy(*recs, pend, (Size) npend * sizeof(SiftPendDelRec));
	if (n_in > 0) memcpy(*recs + npend, recs_in, (Size) n_in * sizeof(SiftPendDelRec));
	return drop_aborted(*recs, sift_pend_del_unpair(*recs, npend + n_in, 0, keep, nkeep), running);
}

static bool
lockfree_view(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPendDelRec *recs_in, int n_in, bool fold, LockfreeView *v)
{
	SiftStructRead read;
	uint64		ver;
	bool volatile ok = false;

	memset(v, 0, sizeof(*v));
	v->settled = InvalidBlockNumber;
	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		v->cd_appends = rel->rd_rel->relkind == RELKIND_INDEX ? sift_part_appends(&rel->rd_locator, (uint32) part_id) : 0;
		if (sift_manifest_find_entry_ver(rel, part_id, key_lo, &v->entry, &ver) &&
			sift_part_tail_read_chain_at(&read, &v->entry, ver, UINT64_MAX, &v->tv) && v->tv.l0_head == InvalidBlockNumber)
		{
			if (fold && v->tv.pd_head != InvalidBlockNumber)
			{
				if (!sift_pend_del_chain_ready(rel, &v->entry, 0, 0, false)) v->nothing_to_do = (n_in == 0);
				else { v->fold_pd = true; v->pend = sift_pend_del_read_unsettled_ro(rel, part_id, v->tv.pd_head, &v->settled, &v->npend, &v->pend_pages, &v->npend_pages, &v->snap); }
			}
			else if (n_in == 0) v->nothing_to_do = true;
			if (!v->nothing_to_do)
			{
				v->n = combine_recs(v->pend, v->npend, recs_in, n_in, &v->recs, &v->keep, &v->nkeep, &v->running);
				v->rm = sift_cdi_remap_load(rel, &v->entry, &v->tv, ver);
				v->parts = sift_manifest_read_parts(rel, &v->entry, &v->nparts);
			}
			ok = true;
		}
	}
	PG_FINALLY(); { sift_struct_read_end(&read); }
	PG_END_TRY();
	return ok;
}

static bool
lockfree_run(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftPendDelRec *recs_in, int n_in,
			 bool fold, const SiftPartSpec *spec, SiftMemTracker *mem, int *resolved_out, bool *range_changed,
			 volatile LockfreeHold *hold, SiftUncommittedGuard *guard, volatile bool *committed)
{
	LockfreeView v;
	SiftPartitionEntry now_entry;
	SiftPartTailView now_tv;
	SiftPartDesc *updated;
	int			nwaiting, nupdated = 0, nrel = 0, resolved = 0, remaining, nsettle = 0, npin = 0, nin_recs = 0, nsettled_pages = 0, nsuffix = 0;
	const bool	budgeted = n_in == 0 && sift_maint_step_active();
	const uint64 budget = budgeted ? sift_f2_step_budget() : 0;
	SiftPendDelRec *waiting = NULL, *suffix = NULL;
	BlockNumber *settled_pages = NULL;
	bool	   *done, raced = false;
	CandSet		cs;
	SiftU64Set	remapped;
	LockfreePartWork *work;
	uint64		gen = 0, gen_end = 0;
	SiftExtent *rel_ext;
	SiftManifestEdit e = {.part_id = part_id,.key_lo = key_lo};
	MemoryContext part_cx;

	(void) spec;
	if (!lockfree_view(rel, part_id, key_lo, recs_in, n_in, fold, &v)) return false;
	if (v.nothing_to_do) { *resolved_out = 0; return true; }
	done = del_array(Max(v.n, 1), sizeof(bool), MCXT_ALLOC_ZERO);
	cs = cand_set(v.recs, v.n);
	work = palloc0(Max(v.nparts, 1) * sizeof(LockfreePartWork));
	part_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift del bulk lockfree part");
	sift_u64_set_init(&remapped, v.rm != NULL ? v.rm->n : 0);
	for (int i = 0; v.rm != NULL && i < v.rm->n; i++) sift_u64_set_add(&remapped, v.rm->slot[i].part_gen);
	remaining = v.n;
	for (int p = 0; p < v.nparts && remaining > 0 && (!budgeted || !sift_maint_step_spent(budget)); p++)
	{
		MemoryContext outer;
		SiftPartDesc *d = &v.parts[p];
		Marks		mk = {.cx = part_cx};
		const SiftDvImage *dead_rows = NULL;
		uint32		ngranules;
		uint16	   *grows;
		bool		unaborted = false;

		CHECK_FOR_INTERRUPTS();
		if (!sift_u64_set_has(&remapped, d->part_gen) && !part_may_hold(&cs.order, d, done)) continue;
		outer = MemoryContextSwitchTo(part_cx);
		locate_part(rel, (uint32) part_id, d, &cs, done, remaining, v.rm, &mk, &dead_rows, &ngranules, &grows, &unaborted);
		if (mk.n > 0)
		{
			LockfreePartWork *w = &work[p];
			w->marks = mk.n;
			if (dead_rows != NULL) w->orig_stream_len = sift_dv_image_header(dead_rows)->stream_len;
			if (!unaborted && sift_dvd_part_takes(d)) w->append = sift_dv_prepare_delta(rel, d, dead_rows, mk.v, mk.n, outer);
			if (w->append == NULL) write_merged_dv(rel, (uint32) part_id, d, dead_rows, &mk, ngranules, grows, &gen, &gen_end, (uint64) (v.nparts - p), guard, &w->out);
			resolved += mk.n; remaining -= mk.n;
		}
		MemoryContextSwitchTo(outer); (void) sift_mem_used(mem); MemoryContextReset(part_cx);
	}
	MemoryContextDelete(part_cx); sift_u64_set_free(&remapped); sift_cd_remap_free(v.rm);
	if (v.fold_pd) SIFT_DEL_FOLD_GATE();
	if (n_in > 0) SIFT_F2_GATE(SIFT_F2_GATE_DEL_PREP);
	uint16 wait = sift_pend_del_wait_reason(rel, false);
	nwaiting = unresolved_waiting(v.recs, v.n, done, v.running, wait, budgeted && sift_maint_step_spent(budget), &waiting);
	/* Microsecond validation + atomic DV-tail/manifest swap under the partition change lock: what was read without it is validated under it, so the reclaim is let back in first */
	sift_horizon_vacuum_read_end(rel); hold->reading = false;
	sift_manifest_lock_pair(rel, part_id, part_id, true); hold->part_locked = true;
	if (key_hi != NULL && !sift_manifest_route_check(rel, part_id, key_lo, key_hi, &now_entry))
		*range_changed = raced = true;
	else if (!del_entry_tail(rel, part_id, key_lo, &now_entry, &now_tv) ||
		now_entry.manifest_blk != v.entry.manifest_blk || now_entry.manifest_gen != v.entry.manifest_gen ||
		now_tv.tail_blk != v.tv.tail_blk || now_tv.l0_head != InvalidBlockNumber ||
		((v.fold_pd || fold) && now_tv.pd_head != v.tv.pd_head) ||
		now_entry.flags != v.entry.flags ||
		(rel->rd_rel->relkind == RELKIND_INDEX &&
		 (now_tv.tail_seq != v.tv.tail_seq || sift_part_appends(&rel->rd_locator, (uint32) part_id) != v.cd_appends)))
		raced = true;
	for (int p = 0; !raced && p < v.nparts; p++)
		if (work[p].orig_stream_len != 0 && sift_dv_stream_len(rel, v.parts[p].dv_blk) != work[p].orig_stream_len) raced = true;
	if (!raced && v.fold_pd && !sift_pend_del_tail_suffix(rel, part_id, &v.snap, v.pend, v.npend, &suffix, &nsuffix))
		raced = true;
	if (raced)
	{
		sift_manifest_lock_pair(rel, part_id, part_id, false); hold->part_locked = false;
		sift_uncommitted_guard_abort_quiet(guard); return false;
	}
	if (v.fold_pd)
	{
		if (v.settled != InvalidBlockNumber) v.settled = sift_pend_del_trim_settled(rel, (uint32) part_id, v.settled, &settled_pages, &nsettled_pages);
		hold->settled = v.settled; hold->settled_pages = settled_pages; hold->nsettled_pages = nsettled_pages;
		nsettle = v.nkeep;
		npin = sift_pend_del_settleable(rel, part_id, v.pend_pages, nsettled_pages == 0 && nsuffix == 0 ? v.npend_pages : 0, nsettle, &nin_recs);
		hold->pend_base = npin > 0 ? v.pend_pages[npin - 1] : v.settled;
	}
	updated = palloc(Max(v.nparts, 1) * sizeof(*updated));
	rel_ext = palloc((Size) (v.nparts + v.npend_pages + nsettled_pages + 1) * sizeof(*rel_ext));
	for (int i = npin; v.fold_pd && i < v.npend_pages + nsettled_pages; i++)
		rel_ext[nrel++] = (SiftExtent) {i < v.npend_pages ? v.pend_pages[i] : settled_pages[i - v.npend_pages], 1};
	for (int p = 0; p < v.nparts; p++)
	{
		LockfreePartWork *w = &work[p];
		SiftPartDesc *d = &v.parts[p];
		if (w->marks == 0) continue;
		sift_derived_request_for_base_part(rel, part_id, d->level > 0 ? SIFT_BASE_COMPRESSED : SIFT_BASE_L0_ROWS, w->marks);
		if (w->append != NULL) apply_dv_delta(rel, d, w->append, updated, &nupdated);
		else { updated[nupdated++] = w->out; sift_dv_extents_push(rel, d, &rel_ext, &nrel); }
	}
	if (v.fold_pd)
		stage_fold_pend(rel, part_id, &now_tv, &e, hold->pend_base, v.keep, nsettle, nin_recs, waiting, nwaiting, wait, suffix, nsuffix, v.snap.tail_wait, &hold->pend_head);
	e.update_parts = updated; e.nupdate = nupdated; e.release = rel_ext; e.nrelease = nrel; e.committed = committed;
	if (e.nupdate > 0 || e.nrelease > 0) sift_manifest_commit(rel, &e);
	else if (e.set_pend_del) sift_part_tail_commit_heads(rel, &now_entry, &now_tv, &e);
	*committed = true; sift_uncommitted_guard_disarm(guard);
	if (!v.fold_pd)
	{
		if (v.nkeep > 0) (void) sift_pend_del_append(rel, part_id, key_lo, v.keep, v.nkeep, 0);
		if (nwaiting > 0) (void) sift_pend_del_append(rel, part_id, key_lo, waiting, nwaiting, wait);
	}
	(void) sift_mem_used(mem);
	sift_manifest_lock_pair(rel, part_id, part_id, false); hold->part_locked = false;
	*resolved_out = resolved;
	return true;
}

static int
del_bulk_locked(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftPendDelRec *recs_in, int n_in, bool fold, const SiftPartSpec *spec, SiftMemTracker *mem, BlockNumber *flush)
{
	SiftPartitionEntry entry, locked;
	SiftPartTailView tv;
	SiftPartDesc *parts, *updated;
	int			nparts, n = n_in, nupdated = 0, nrel = 0, npend = 0, npend_pages = 0, nsettled_pages = 0;
	int			nkeep, nsettle, npin, nin_recs, nwaiting, remaining = 0;
	int volatile resolved = 0, v_nsettled_pages = 0;
	const bool budgeted = n_in == 0 && sift_maint_step_active();
	const uint64 budget = budgeted ? sift_f2_step_budget() : 0;
	BlockNumber settled = InvalidBlockNumber, *pend_pages = NULL, *settled_pages = NULL;
	BlockNumber *volatile v_settled_pages = NULL;
	BlockNumber volatile v_settled = InvalidBlockNumber, v_pend_head = InvalidBlockNumber, v_pend_base = InvalidBlockNumber;
	SiftPendDelRec *recs, *keep, *waiting = NULL, *pend = NULL;
	bool	   *done, *running, slab_busy = false;
	bool volatile v_committed = false;
	CandSet		cs;
	SiftU64Set	remapped;
	uint64		gen = 0, gen_end = 0;
	SiftCdRemapMap *rm;
	SiftExtent *rel_ext;
	SiftManifestEdit e = {.part_id = part_id,.key_lo = key_lo};
	MemoryContext outer_cx = CurrentMemoryContext, part_cx = sift_mem_allocset_create(outer_cx, "sift del bulk part");
	SiftUncommittedGuard guard;

	sift_uncommitted_guard_init(&guard, rel);
	if (key_hi != NULL) { if (!sift_l0_lock_range(rel, part_id, key_lo, key_hi, &locked)) { MemoryContextDelete(part_cx); return -1; } }
	else sift_manifest_lock_part(rel, &part_id, &key_lo, &locked);
	PG_TRY();
	{
		entry = locked; sift_part_tail_read(rel, &entry, &tv); e.part_id = part_id; e.key_lo = key_lo;
		fold = fold && (tv.pd_head == InvalidBlockNumber || sift_pend_del_chain_ready(rel, &entry, 0, 0, flush != NULL));
		if (n_in == 0 && (!fold || tv.pd_head == InvalidBlockNumber)) goto done;
		if (fold && tv.pd_head != InvalidBlockNumber)
			pend = sift_pend_del_read_unsettled(rel, part_id, tv.pd_head, &settled, &npend, &pend_pages, &npend_pages, &settled_pages, &nsettled_pages);
		v_settled = v_pend_base = settled; v_settled_pages = settled_pages; v_nsettled_pages = nsettled_pages;
		n = combine_recs(pend, npend, recs_in, n_in, &recs, &keep, &nkeep, &running);
		nsettle = fold ? nkeep : 0;
		npin = sift_pend_del_settleable(rel, part_id, pend_pages, fold && nsettled_pages == 0 ? npend_pages : 0, nsettle, &nin_recs);
		v_pend_base = npin > 0 ? pend_pages[npin - 1] : settled;
		done = del_array(n, sizeof(bool), MCXT_ALLOC_ZERO);
		if (tv.l0_head != InvalidBlockNumber)
		{
			int			absorbed = sift_del_slab_flush(rel, part_id, key_lo, spec, tv.l0_head, recs, n, done);

			slab_busy = absorbed == SIFT_DEL_SLAB_BUSY;
			if (slab_busy && flush != NULL)
			{
				sift_pend_del_release_trimmed(rel, part_id, key_lo, v_settled, settled_pages, nsettled_pages, false);
				*flush = tv.l0_head;
				goto done;
			}
			if (absorbed >= 0) { resolved += absorbed; sift_manifest_find_key(rel, key_lo, &entry); sift_part_tail_read(rel, &entry, &tv); }
		}
		rm = sift_cdi_remap_load(rel, &entry, &tv, 0);
		parts = sift_manifest_read_parts(rel, &entry, &nparts);
		cs = cand_set(recs, n);
		updated = palloc(Max(nparts, 1) * sizeof(*updated));
		rel_ext = palloc((Size) (nparts + npend_pages + nsettled_pages + 1) * sizeof(*rel_ext));
		for (int i = npin; i < npend_pages; i++) rel_ext[nrel++] = (SiftExtent) {pend_pages[i], 1};
		for (int i = 0; i < nsettled_pages; i++) rel_ext[nrel++] = (SiftExtent) {settled_pages[i], 1};
		sift_u64_set_init(&remapped, rm != NULL ? rm->n : 0);
		for (int i = 0; rm != NULL && i < rm->n; i++) sift_u64_set_add(&remapped, rm->slot[i].part_gen);
		for (int i = 0; i < n; i++) remaining += !done[i];
		for (int p = 0; p < nparts && remaining > 0 && (!budgeted || !sift_maint_step_spent(budget)); p++)
		{
			MemoryContext outer;
			SiftPartDesc *d = &parts[p];
			Marks		mk = {.cx = part_cx};
			const SiftDvImage *dead_rows = NULL;
			SiftDvAppend *append = NULL;
			uint32		ngranules;
			uint16	   *grows;
			bool		unaborted = false;

			CHECK_FOR_INTERRUPTS();
			if (!sift_u64_set_has(&remapped, d->part_gen) && !part_may_hold(&cs.order, d, done))
				continue;
			outer = MemoryContextSwitchTo(part_cx);
			locate_part(rel, (uint32) part_id, d, &cs, done, remaining, rm, &mk, &dead_rows, &ngranules, &grows, &unaborted);
			if (mk.n > 0 && !unaborted && sift_dvd_part_takes(d))
				append = sift_dv_prepare_delta(rel, d, dead_rows, mk.v, mk.n, part_cx);
			if (append != NULL)
				apply_dv_delta(rel, d, append, updated, &nupdated);
			else if (mk.n > 0)
			{
				write_merged_dv(rel, (uint32) part_id, d, dead_rows, &mk, ngranules, grows, &gen, &gen_end, (uint64) (nparts - p), &guard, &updated[nupdated++]);
				sift_dv_extents_push(rel, d, &rel_ext, &nrel);
			}
			if (mk.n > 0) sift_derived_request_for_base_part(rel, part_id, d->level > 0 ? SIFT_BASE_COMPRESSED : SIFT_BASE_L0_ROWS, mk.n);
			resolved += mk.n; remaining -= mk.n;
			MemoryContextSwitchTo(outer); (void) sift_mem_used(mem); MemoryContextReset(part_cx);
		}
		sift_u64_set_free(&remapped); sift_cd_remap_free(rm);
		uint16 wait = sift_pend_del_wait_reason(rel, slab_busy);

		SIFT_DEL_FOLD_GATE();
		nwaiting = unresolved_waiting(recs, n, done, running, wait, budgeted && sift_maint_step_spent(budget), &waiting);
		e.update_parts = updated; e.nupdate = nupdated;
		if (fold)
			stage_fold_pend(rel, part_id, &tv, &e, v_pend_base, keep, nsettle, nin_recs, waiting, nwaiting, wait, NULL, 0, 0, &v_pend_head);
		e.release = rel_ext; e.nrelease = nrel; e.committed = &v_committed;
		if (e.nupdate > 0 || e.nrelease > 0) sift_manifest_commit(rel, &e);
		else if (e.set_pend_del) sift_part_tail_commit_heads(rel, &entry, &tv, &e);
		v_committed = true;
		sift_uncommitted_guard_disarm(&guard);
		if (nkeep > nsettle)
			(void) sift_pend_del_append(rel, part_id, key_lo, keep + nsettle, nkeep - nsettle, 0);
		if (!fold && nwaiting > 0)
			(void) sift_pend_del_append(rel, part_id, key_lo, waiting, nwaiting, wait);
		(void) sift_mem_used(mem);
done:
		;
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(outer_cx);
		edata = CopyErrorData();
		FlushErrorState();
		if (!v_committed)
		{
			HOLD_INTERRUPTS();
			sift_pend_del_release_until(rel, part_id, v_pend_head, v_pend_base);
			sift_pend_del_release_trimmed(rel, part_id, key_lo, v_settled, v_settled_pages, v_nsettled_pages, true);
			RESUME_INTERRUPTS();
		}
		sift_uncommitted_guard_finish(&guard, v_committed);
		sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	sift_uncommitted_guard_disarm(&guard);
	MemoryContextDelete(part_cx);
	sift_part_lock_release(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
	return resolved;
}

/*
 * An attempt reads the parts and their vectors with no part lock held: under the guard that keeps the reclaim from reusing their blocks, which it lets go before it takes the part lock
 * to validate and swap. On an error the vectors it staged are noted for the sweep, and the guard or the part lock it still holds is let go
 */
static bool
lockfree_attempt(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftPendDelRec *recs_in, int n_in, bool fold, const SiftPartSpec *spec, SiftMemTracker *mem, int *resolved, bool *range_changed)
{
	volatile LockfreeHold hold = {.reading = true,.settled = InvalidBlockNumber,.pend_head = InvalidBlockNumber,.pend_base = InvalidBlockNumber};
	MemoryContext old_cx = CurrentMemoryContext;
	bool volatile ok = false, committed = false;
	SiftUncommittedGuard guard;

	sift_uncommitted_guard_init(&guard, rel);
	sift_horizon_vacuum_read_begin(rel);
	PG_TRY(); { ok = lockfree_run(rel, part_id, key_lo, key_hi, recs_in, n_in, fold, spec, mem, resolved, range_changed, &hold, &guard, &committed); }
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx); edata = CopyErrorData(); FlushErrorState();
		if (!committed && hold.part_locked)
		{
			HOLD_INTERRUPTS();
			sift_pend_del_release_until(rel, part_id, hold.pend_head, hold.pend_base);
			sift_pend_del_release_trimmed(rel, part_id, key_lo, hold.settled, hold.settled_pages, hold.nsettled_pages, true);
			RESUME_INTERRUPTS();
		}
		if (hold.reading) sift_horizon_vacuum_read_end(rel);
		if (hold.part_locked) sift_manifest_lock_pair(rel, part_id, part_id, false);
		sift_uncommitted_guard_finish(&guard, committed);
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	if (hold.reading) sift_horizon_vacuum_read_end(rel);
	sift_uncommitted_guard_disarm(&guard);
	return ok;
}

#define SIFT_DEL_LOCKFREE_RETRIES 4

static int
del_bulk(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftPendDelRec *recs_in, int n_in, bool fold, const SiftPartSpec *spec, SiftMemTracker *mem)
{
	bool		nested = sift_part_lock_mode_held(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock);
	const int	max_retries = (int) sift_limit(del_lockfree_retries, SIFT_DEL_LOCKFREE_RETRIES);

	if (!nested && (n_in > 0 || fold) && spec != NULL)
	{
		bool		fell_back_l0 = false;

		for (int attempt = 0; attempt < max_retries; attempt++)
		{
			SiftPartitionEntry probe;
			SiftPartTailView tv;
			MemoryContext attempt_cx, prev_cx;
			int			resolved = 0;
			bool		ok, range_changed = false;

			if (attempt > 0) { CHECK_FOR_INTERRUPTS(); if (n_in == 0 && sift_maint_step_active() && sift_maint_step_spent(sift_f2_step_budget())) return 0; }
			if (key_hi != NULL && !sift_manifest_route_check(rel, part_id, key_lo, key_hi, &probe)) return -1;
			if (!del_entry_tail(rel, part_id, key_lo, &probe, &tv)) return key_hi != NULL ? -1 : 0;
			if (tv.l0_head != InvalidBlockNumber) { fell_back_l0 = true; break; }
			if (n_in == 0 && tv.pd_head == InvalidBlockNumber) return 0;
			attempt_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift del bulk attempt");
			prev_cx = MemoryContextSwitchTo(attempt_cx);
			ok = lockfree_attempt(rel, part_id, key_lo, key_hi, recs_in, n_in, fold, spec, mem, &resolved, &range_changed);
			MemoryContextSwitchTo(prev_cx); MemoryContextDelete(attempt_cx);
			if (range_changed) return -1;
			if (ok) return resolved;
		}
		if (!fell_back_l0 && n_in == 0 && sift_maint_step_active()) return 0;
	}
	for (int tries = 0; tries <= max_retries; tries++)
	{
		MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift del bulk locked"), prev = MemoryContextSwitchTo(cx);
		BlockNumber flush = InvalidBlockNumber;
		int			resolved = del_bulk_locked(rel, part_id, key_lo, key_hi, recs_in, n_in, fold, spec, mem, !nested && key_hi == NULL && tries < max_retries ? &flush : NULL);

		MemoryContextSwitchTo(prev); MemoryContextDelete(cx);
		if (resolved < 0 || flush == InvalidBlockNumber || (n_in == 0 && sift_maint_step_spent(sift_f2_step_budget()))) return resolved;
		(void) sift_l0_slab_flush_at(rel, part_id, key_lo, spec, flush);
	}
	return 0;
}

/* The rows are located and the vectors made in a context of their own, under the maintenance budget: what a flush of a bulk delete allocates is gone with it, whatever context the caller is in */
int
sift_del_bulk_range(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *key_hi, const SiftPendDelRec *recs_in, int n_in, bool fold, const SiftPartSpec *spec)
{
	SiftMemTracker mem;
	MemoryContext old;
	int			resolved;

	if (n_in == 0) { SiftPartitionEntry entry; SiftPartTailView tv; if (del_entry_tail(rel, part_id, key_lo, &entry, &tv) && tv.pd_head == InvalidBlockNumber) return 0; }
	sift_mem_init(&mem, "f2_bulkdelete", CurrentMemoryContext, true, SIFT_BUDGET_MAINT_MEM, 1, 1);
	old = MemoryContextSwitchTo(mem.root_cx);
	resolved = del_bulk(rel, part_id, key_lo, key_hi, recs_in, n_in, fold, spec, &mem);
	MemoryContextSwitchTo(old); sift_mem_end(&mem);
	return resolved;
}

int
sift_del_bulk(Relation rel, uint64 part_id, const uint8 *key_lo, const SiftPendDelRec *recs_in, int n_in, bool fold, const SiftPartSpec *spec)
{ return sift_del_bulk_range(rel, part_id, key_lo, NULL, recs_in, n_in, fold, spec); }
