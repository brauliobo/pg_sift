/*
 * table/f2/col_delta/compact.c - the fold of a chain of column delta pages into the parts a compaction rewrites, and the records that outlive it.
 *
 * A record folds when its writer committed before the horizon, so that no snapshot can tell the patch from a frozen value; an aborted writer's record and one of a part that is gone are
 * dropped; every other record stays, remapped to the new part when its part is the one rewritten. A row's records are in the order of their writers' serialization, so that once one of
 * them has to stay every later one of the row stays too (a fold of a later patch under an earlier one that stays would put the earlier value over it). The chain is classified a page at
 * a time, in the order it was written, and what is held of it is a nibble for each record (its fate) and the addresses the records that move name: never the chain, and no record. The
 * records that stay are read again from the pages when they are written.
 */
#include "postgres.h"

#include "miscadmin.h"
#include "utils/memutils.h"
#include "common/hashfn.h"

#include "core/memtrack.h"
#include "table/f2/col_delta/batch_enc.h"
#include "table/f2/col_delta/col_delta.h"

#include "table/f2/col_delta/fold_store.h"

static bool
in_sorted(const uint64 *v, int n, uint64 x)
{
	int			lo = 0,
				hi = n;

	while (lo < hi)
	{
		int			mid = lo + (hi - lo) / 2;

		if (v[mid] < x)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo < n && v[lo] == x;
}

static SiftColDeltaClass
class_of(bool eligible, SiftHorizonStatus st, bool rewritten)
{
	if (st == SIFT_H_ABORTED)
		return SIFT_CDC_DROP;
	if (!rewritten)
		return SIFT_CDC_CARRY_KEEP;
	return st == SIFT_H_COMMITTED_OLD && eligible ? SIFT_CDC_FOLD : SIFT_CDC_CARRY_REMAP;
}

/* ---- the class of a record as the records of a chain go by ---- */

struct SiftColDeltaPass
{
	const uint64 *gens;
	int			ngens;
	const uint64 *live;
	int			nlive;
	const SiftColDeltaHorizon *hz;
	uint32		fold_limit;
	FoldStore  *blocked;
};

SiftColDeltaPass *
sift_col_delta_pass_begin(const uint64 *gens, int ngens, const uint64 *live, int nlive, const SiftColDeltaHorizon *hz, uint32 fold_limit)
{
	SiftColDeltaPass *p = palloc0(sizeof(SiftColDeltaPass));

	p->gens = gens;
	p->ngens = ngens;
	p->live = live;
	p->nlive = nlive;
	p->hz = hz;
	p->fold_limit = fold_limit;
	return p;
}

void
sift_col_delta_pass_end(SiftColDeltaPass *p)
{
	fold_store_free(p->blocked);
	pfree(p);
}

static bool
blocked(SiftColDeltaPass *p, const SiftColDeltaEntryHdr *h, bool add)
{
	FoldKey		key = {h->part_gen, ((uint64) h->granule_id << 16) | (h->row_ordinal & ~63)};
	uint64		bit = UINT64CONST(1) << (h->row_ordinal % 64);
	FoldValue  *range;

	if (!p->blocked)
	{
		if (!add)
			return false;
		p->blocked = fold_store_new();
	}
	range = fold_value(p->blocked, key, add);
	if (add)
		range->bits |= bit;
	return range && (range->bits & bit) != 0;
}

/*
 * What happens to the record: it goes with an aborted writer or a gone part, folds into its part, or stays (remapped when its part is rewritten). A row's records are in the order of their
 * writers' serialization, so once one of them stays every later one of the row stays too: a fold of a later patch under an earlier one that stays would put the earlier value over it.
 */
SiftColDeltaClass
sift_col_delta_pass_class(SiftColDeltaPass *p, const uint8 *rec, uint32 seq, bool *settled, FullTransactionId *fxid)
{
	SiftColDeltaEntryHdr h;
	SiftHorizonStatus st;
	SiftColDeltaClass	cls;

	memcpy(&h, rec, sizeof(h));
	*settled = false;
	if (!in_sorted(p->live, p->nlive, h.part_gen))
		return SIFT_CDC_DROP;
	st = p->hz->status(p->hz->ctx, h.xmin, fxid);
	*settled = st == SIFT_H_COMMITTED_OLD;
	cls = class_of(seq < p->fold_limit, st, in_sorted(p->gens, p->ngens, h.part_gen));
	if (cls == SIFT_CDC_CARRY_REMAP)
		(void) blocked(p, &h, true);
	else if (cls == SIFT_CDC_FOLD && blocked(p, &h, false))
		cls = SIFT_CDC_CARRY_REMAP;
	return cls;
}

/* ---- the records of the pages of a source ---- */

typedef struct PageRecs
{
	SiftColDeltaRecs it;
	uint32		left;
} PageRecs;

static SiftColDeltaEntryHdr recs_take(PageRecs *r, const uint8 **rec);

/* The first nrecords records of page i (the rows of its batches as records), past the ones the source skips: the page is there until the next is taken, and a record until the next of its page */
static void
page_recs(PageRecs *r, const SiftColDeltaPageSource *src, int i)
{
	uint32		count;
	const char *page = src->page(src->ctx, i, &count);
	const uint8 *rec;

	sift_col_delta_recs_init(&r->it, sift_col_delta_page_first(page), sift_col_delta_page_end(page));
	r->left = count;
	for (uint32 k = 0; i == 0 && k < src->skip; k++)
		(void) recs_take(r, &rec);
}

static bool
recs_more(const PageRecs *r)
{
	return r->left > 0 && sift_col_delta_recs_more(&r->it);
}

static SiftColDeltaEntryHdr
recs_take(PageRecs *r, const uint8 **rec)
{
	SiftColDeltaEntryHdr h;
	bool		got = sift_col_delta_recs_next(&r->it, rec, &h);

	SIFT_INVARIANT(got, "a column delta page has fewer records than its summary says");
	r->left--;
	return h;
}

/* The new address a record of a sift_col index holds (its first column), 0 when it holds none */
static uint64
record_new_tid(const uint8 *rec, const SiftColDeltaEntryHdr *h)
{
	SiftColDeltaPatch col;

	if ((h->flags & SIFT_CDENT_FLAG_LEAF_ADDR) == 0 || h->ncols == 0 || sift_col_delta_decode_col(rec + sizeof(*h), rec + h->rec_bytes, &col) == NULL || col.attnum != SIFT_CD_ATT_TID_REMAP)
		return 0;
	return (uint64) col.val.i;
}

/* ---- the fate of a record: what the plan holds of it ---- */

enum
{
	FATE_GONE,
	FATE_STAYS,					/* in its page, as it is */
	FATE_MOVES,					/* of a part being rewritten: its address changes */
	FATE_MASK = 3,
	FATE_SETTLED = 4,			/* its writer committed before the horizon */
	FATE_FREEZE = 8
};

static uint8
fate_of(const SiftColDeltaCompactPlan *plan, uint32 seq)
{
	FoldValue  *word = plan->fate ? fold_value(plan->fate, (FoldKey) {0, seq / 16}, false) : NULL;

	return word ? (word->bits >> (seq % 16 * 4)) & 15 : FATE_GONE;
}

static void
fate_set(SiftColDeltaCompactPlan *plan, uint32 seq, uint8 fate)
{
	int			shift = seq % 16 * 4;
	FoldValue  *word;

	if (!plan->fate)
		plan->fate = fold_store_new();
	word = fold_value(plan->fate, (FoldKey) {0, seq / 16}, true);
	word->bits = (word->bits & ~(UINT64CONST(15) << shift)) | ((uint64) fate << shift);
}

static void
want_add(SiftColDeltaCompactPlan *plan, uint64 tid)
{
	FoldValue  *v;

	if (!plan->want)
		plan->want = fold_store_new();
	v = fold_value(plan->want, (FoldKey) {0, tid}, true);
	if (!v->placed)
	{
		v->placed = true;
		plan->nwant++;
	}
}

/* ---- the records a later record of the row writes over ---- */

typedef struct SeenPatch
{
	uint64		tid;
	uint64		part_gen;
	uint32		granule_id;
	uint16		row_ordinal;
	int16		attnum;
} SeenPatch;

typedef struct SeenEntry
{
	SeenPatch	key;
	uint8		status;
} SeenEntry;

#define SH_PREFIX	seen_patches
#define SH_ELEMENT_TYPE SeenEntry
#define SH_KEY_TYPE SeenPatch
#define SH_KEY		key
#define SH_HASH_KEY(tb, key) hash_bytes((const unsigned char *) &(key), sizeof(SeenPatch))
#define SH_EQUAL(tb, a, b) (memcmp(&(a), &(b), sizeof(SeenPatch)) == 0)
#define SH_SCOPE	static inline
#define SH_GROW_MIN_FILLFACTOR SH_FILLFACTOR
#define SH_DECLARE
#define SH_DEFINE
#include "lib/simplehash.h"

typedef struct SeenPatches
{
	seen_patches_hash *entries;
	SeenPatch  *fifo;
	uint32		cap;
	uint32		fifo_cap;
	uint32		next;
} SeenPatches;

static uint32
seen_patch_budget_cap(void)
{
	Size		slice = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 4) / 4;
	Size		per = sizeof(SeenPatch) + sizeof(SeenEntry) * 2;
	Size		cap = slice / per;

	return (uint32) Min(Max(cap, (Size) 1024), (Size) (MaxAllocSize / sizeof(SeenEntry)) / 2);
}

/* Losing a witness to eviction leaves an older patch in the chain. */
static bool
seen_patch(SeenPatches *seen, SeenPatch key)
{
	bool		found;

	if (seen->entries->members == seen->cap)
	{
		if (seen_patches_lookup(seen->entries, key) != NULL)
			return true;
		seen_patches_delete(seen->entries, seen->fifo[seen->next]);
	}
	seen_patches_insert(seen->entries, key, &found);
	if (!found)
	{
		if (seen->next >= seen->fifo_cap)
		{
			uint32		ncap = Min(Max(seen->fifo_cap * 2, 256), seen->cap);

			/* check-memory: allow witness FIFO bounded by seen->cap from maintenance_work_mem */
			seen->fifo = seen->fifo ? repalloc(seen->fifo, sizeof(SeenPatch) * ncap) : palloc(sizeof(SeenPatch) * ncap);
			seen->fifo_cap = ncap;
		}
		seen->fifo[seen->next] = key;
		seen->next = (seen->next + 1) % seen->cap;
	}
	return found;
}

/* Drop a settled patch only if every attribute was overwritten by a later settled patch of the same row. */
static bool
record_overwritten(SeenPatches *seen, const uint8 *rec, const SiftColDeltaEntryHdr *h)
{
	const uint8 *p = rec + sizeof(*h),
			   *end = rec + h->rec_bytes;
	SeenPatch	key = {.tid = sift_col_delta_hdr_tid(h),.part_gen = h->part_gen,.granule_id = h->granule_id,.row_ordinal = h->row_ordinal};
	bool		overwritten = true;

	for (int k = 0; k < h->ncols; k++)
	{
		SiftColDeltaPatch col;

		p = sift_col_delta_decode_col(p, end, &col);
		SIFT_INVARIANT(p != NULL, "a column delta page was read before it was checked");
		key.attnum = col.attnum;
		overwritten &= seen_patch(seen, key);
	}
	return overwritten;
}

static void
walk_record(SeenPatches *seen, SiftColDeltaCompactPlan *plan, const uint8 *rec, uint32 seq)
{
	uint8		fate = fate_of(plan, seq);
	SiftColDeltaEntryHdr h;

	if ((fate & FATE_MASK) == FATE_GONE)
		return;
	memcpy(&h, rec, sizeof(h));
	if ((fate & FATE_SETTLED) != 0 && h.ncols > 0 && (h.flags & SIFT_CDENT_FLAG_LEAF_ADDR) == 0 && record_overwritten(seen, rec, &h))
	{
		fate_set(plan, seq, FATE_GONE);
		plan->ndropped++;
		plan->ncarry--;
		return;
	}
	if ((fate & FATE_MASK) == FATE_MOVES)
		want_add(plan, sift_col_delta_hdr_tid(&h));
}

/* The records of the chain from the latest page to the first, and the addresses that the ones that move name, ascending */
static void
walk_back(const SiftColDeltaPageSource *src, SiftColDeltaCompactPlan *plan)
{
	SeenPatches *seen = palloc0(sizeof(*seen));
	uint32		end = plan->nrecords;

	seen->cap = seen_patch_budget_cap();
	seen->entries = seen_patches_create(CurrentMemoryContext, Min(seen->cap, 256), NULL);
	seen->next = 0;
	for (int i = src->npages - 1; i >= 0; i--)
	{
		PageRecs	r;
		uint32		n = 0,
					off_cap;
		Size		bytes = 0,
					cap = BLCKSZ;
		uint32	   *off;
		uint8	   *recs;

		CHECK_FOR_INTERRUPTS();
		page_recs(&r, src, i);
		/* check-memory: allow one decoded page of records and their offsets */
		off_cap = Max(Min(r.left, 256), 1);
		off = palloc(off_cap * sizeof(uint32));
		recs = palloc(cap);
		while (recs_more(&r))
		{
			const uint8 *rec;
			SiftColDeltaEntryHdr h = recs_take(&r, &rec);

			if (n == off_cap)
			{
				off_cap *= 2;
				off = repalloc(off, off_cap * sizeof(uint32));
			}
			if (bytes + h.rec_bytes > cap)
			{
				cap = Max(2 * cap, bytes + h.rec_bytes);
				recs = repalloc(recs, cap);
			}
			off[n++] = bytes;
			memcpy(recs + bytes, rec, h.rec_bytes);
			bytes += h.rec_bytes;
		}
		end -= n;
		for (int k = (int) n - 1; k >= 0; k--)
			walk_record(seen, plan, recs + off[k], end + k);
		pfree(recs);
		pfree(off);
	}
	seen_patches_destroy(seen->entries);
	if (seen->fifo != NULL)
		pfree(seen->fifo);
	pfree(seen);
}

/*
 * Classifies every record of the chain as its pages come, oldest first: what is read of a page is dropped when the next is taken, so what is held is the fate of each record, and the records that changed. gens: the parts being rewritten, live: every part the partition has, both ascending. Only the first
 * fold_limit records may fold (the ones a pass saw before it wrote its parts: the others came while it wrote).
 */
static void
stream_records(const SiftColDeltaPageSource *src, const uint64 *gens, int ngens, const uint64 *live, int nlive, const SiftColDeltaHorizon *hz, uint32 fold_limit,
			   bool freeze, SiftColDeltaCompactPlan *plan)
{
	SiftColDeltaPass *pass = sift_col_delta_pass_begin(gens, ngens, live, nlive, hz, fold_limit);
	uint32		seq = 0;

	memset(plan, 0, sizeof(*plan));
	plan->stripped = InvalidFullTransactionId;
	for (int i = 0; i < src->npages; i++)
	{
		PageRecs	r;

		CHECK_FOR_INTERRUPTS();
		page_recs(&r, src, i);
		while (recs_more(&r))
		{
			const uint8 *rec;
			SiftColDeltaEntryHdr h = recs_take(&r, &rec);
			FullTransactionId fxid = InvalidFullTransactionId;
			bool		settled;
			SiftColDeltaClass cls = sift_col_delta_pass_class(pass, rec, seq, &settled, &fxid);

			if (cls == SIFT_CDC_DROP)
				plan->ndropped++;
			else if (cls == SIFT_CDC_FOLD)
			{
				plan->nfolded++;
				plan->stripped = sift_fxid_max(plan->stripped, fxid);
			}
			else
			{
				uint8		fate = cls == SIFT_CDC_CARRY_REMAP ? FATE_MOVES : FATE_STAYS;

				if (settled)
				{
					fate |= FATE_SETTLED;
					if (freeze && TransactionIdIsNormal(h.xmin))
					{
						fate |= FATE_FREEZE;
						plan->stripped = sift_fxid_max(plan->stripped, fxid);
					}
				}
				fate_set(plan, seq, fate);
				plan->ncarry++;
			}
			seq++;
		}
	}
	plan->nrecords = (int) seq;
	sift_col_delta_pass_end(pass);
	walk_back(src, plan);
}

/* The records that stay are what the plan says of each: written by sift_col_delta_compact_carry */
void
sift_col_delta_compact_stream(const SiftColDeltaPageSource *src, const uint64 *gens, int ngens, const uint64 *live, int nlive, const SiftColDeltaHorizon *hz, uint32 fold_limit,
							  SiftColDeltaCompactPlan *plan)
{
	stream_records(src, gens, ngens, live, nlive, hz, fold_limit, false, plan);
}

void
sift_col_delta_freeze_plan(const SiftColDeltaPageSource *src, const uint64 *live, int nlive, const SiftColDeltaHorizon *hz, SiftColDeltaCompactPlan *plan)
{
	stream_records(src, NULL, 0, live, nlive, hz, 0, true, plan);
}

typedef struct ChainSource
{
	const SiftColDeltaChain *chain;
} ChainSource;

static const char *
chain_page(void *ctx, int i, uint32 *count)
{
	*count = UINT32_MAX;
	return sift_col_delta_chain_page(((const ChainSource *) ctx)->chain, i);
}

void
sift_col_delta_compact_plan(const SiftColDeltaChain *chain, const uint64 *gens, int ngens, const uint64 *live, int nlive, const SiftColDeltaHorizon *hz, uint32 fold_limit,
							SiftColDeltaCompactPlan *plan)
{
	ChainSource cs = {chain};
	SiftColDeltaPageSource src = {.ctx = &cs,.npages = chain->npages,.page = chain_page};

	sift_col_delta_compact_stream(&src, gens, ngens, live, nlive, hz, fold_limit, plan);
}

void
sift_col_delta_compact_plan_free(SiftColDeltaCompactPlan *plan)
{
	fold_store_free(plan->fate);
	fold_store_free(plan->want);
	memset(plan, 0, sizeof(*plan));
}

/* ---- applying the fold ---- */

bool
sift_col_delta_fold_apply(SiftRowBuf *rb, int leaf, const SiftColDeltaPatch *p, const char **old_ref, uint32 *old_ref_len)
{
	int			r = p->row_ordinal;
	bool		replaced_wide = false;

	SIFT_INVARIANT(!sift_rowbuf_is_child(rb, leaf), "a column delta cannot target element child column %d", leaf);
	SIFT_INVARIANT(SIFT_CDCOL_KIND(p->flags) == rb->kinds[leaf], "a column delta of attribute %d is of another kind than its column", p->attnum);
	if (rb->tag[leaf][r] == SIFT_COLTAG_WIDE_BLOB && rb->xpay != NULL && rb->xpay[leaf] != NULL && rb->xpay[leaf][r] != NULL)
	{
		*old_ref = rb->xpay[leaf][r];
		*old_ref_len = rb->xplen[leaf][r];
		rb->xpay[leaf][r] = NULL;
		rb->xplen[leaf][r] = 0;
		replaced_wide = true;
	}
	rb->tag[leaf][r] = (p->flags & SIFT_CDCOL_HAS_TAG) != 0 ? p->tag : 0;
	rb->isnull[leaf][r] = (p->flags & SIFT_CDCOL_IS_NULL) != 0;
	if (rb->kinds[leaf] == SIFT_CELL_INT)
		rb->i[leaf][r] = rb->isnull[leaf][r] ? 0 : p->val.i;
	else if (rb->kinds[leaf] == SIFT_CELL_F8)
		rb->f[leaf][r] = rb->isnull[leaf][r] ? 0 : p->val.f;
	else
	{
		char	   *copy = NULL;

		if (!rb->isnull[leaf][r])
		{
			copy = MemoryContextAlloc(rb->cx, (Size) p->vlen + 1);
			memcpy(copy, p->val.s, p->vlen);
			copy[p->vlen] = '\0';
		}
		rb->s[leaf][r] = copy;
		rb->slen[leaf][r] = rb->isnull[leaf][r] ? 0 : p->vlen;
	}
	return replaced_wide;
}

/* ---- what stays ---- */

static bool
moved_to(FoldStore *moves, uint64 tid, SiftColDeltaEntryHdr *h)
{
	FoldValue  *mv = moves ? fold_value(moves, (FoldKey) {0, tid}, false) : NULL;

	if (mv == NULL)
		return false;
	h->part_gen = mv->gen;
	h->granule_id = mv->granule;
	h->row_ordinal = mv->row;
	return true;
}

/* The records of recs (n bytes) after the ones of page, whose batch goes out when the next does not fit it */
static void
carry_put(SiftColDeltaBatch *page, FullTransactionId next, const uint8 *recs, uint32 n, SiftColDeltaEmit emit, void *emit_ctx)
{
	for (uint32 off = 0; off < n;)
	{
		SiftColDeltaEntryHdr h;

		memcpy(&h, recs + off, sizeof(h));
		if (page->nentries > 0 && page->nbytes + h.rec_bytes > SIFT_COL_DELTA_PAGE_ROOM)
		{
			emit(emit_ctx, page);
			memset(page, 0, sizeof(*page));
		}
		sift_col_delta_batch_add(page, next, recs + off);
		off += h.rec_bytes;
	}
}

/* The record as it is carried: a record that moves goes to the row it is now (false: the row is gone) */
static bool
carried(const SiftColDeltaCompactPlan *plan, uint32 seq, FoldStore **mm, const SiftColDeltaRemap *remap, const uint8 *rec, uint8 *buf, SiftColDeltaEntryHdr *h)
{
	uint8		fate = fate_of(plan, seq);

	if ((fate & FATE_MASK) == FATE_GONE)
		return false;
	memcpy(h, rec, sizeof(*h));
	memcpy(buf, rec, h->rec_bytes);
	if ((fate & FATE_FREEZE) != 0)
	{
		h->xmin = FrozenTransactionId;
		h->cid = FirstCommandId;
		h->flags &= ~SIFT_CDENT_FLAG_SUBXID;
		memcpy(buf, h, sizeof(*h));
	}
	if ((fate & FATE_MASK) == FATE_MOVES)
	{
		uint64		tid = sift_col_delta_hdr_tid(h);
		uint64		new_tid = record_new_tid(buf, h);

		if (!remap->locate(remap->ctx, tid, &h->part_gen, &h->granule_id, &h->row_ordinal) && !moved_to(*mm, tid, h))
			return false;
		if (new_tid != 0)
		{
			if (!*mm)
				*mm = fold_store_new();
			*fold_value(*mm, (FoldKey) {0, new_tid}, true) =
				(FoldValue) {.gen = h->part_gen,.granule = h->granule_id,.row = h->row_ordinal,.placed = true};
		}
		memcpy(buf, h, sizeof(*h));
	}
	return true;
}

struct SiftColDeltaCarry
{
	FoldStore  *mm;
	SiftColDeltaBatch page;
	SiftColDeltaRun run;
	uint8		out[SIFT_COL_DELTA_RUN_OUT_BYTES];
	FullTransactionId next;
	SiftColDeltaEmit emit;
	void	   *emit_ctx;
};

SiftColDeltaCarry *
sift_col_delta_carry_begin(SiftColDeltaEmit emit, void *emit_ctx)
{
	SiftColDeltaCarry *c = palloc0(sizeof(SiftColDeltaCarry));

	c->emit = emit;
	c->emit_ctx = emit_ctx;
	sift_col_delta_run_init(&c->run);
	return c;
}

void
sift_col_delta_carry_feed(SiftColDeltaCarry *c, const SiftColDeltaCompactPlan *plan, const SiftColDeltaPageSource *src, FullTransactionId next, const SiftColDeltaRemap *remap)
{
	uint32		seq = 0;

	c->next = next;
	for (int i = 0; i < src->npages; i++)
	{
		PageRecs	r;

		CHECK_FOR_INTERRUPTS();
		page_recs(&r, src, i);
		while (recs_more(&r))
		{
			uint8		buf[SIFT_COL_DELTA_MAX_REC_BYTES];
			SiftColDeltaEntryHdr h;
			const uint8 *rec;

			(void) recs_take(&r, &rec);
			if (!carried(plan, seq++, &c->mm, remap, rec, buf, &h))
				continue;
			carry_put(&c->page, next, c->out, sift_col_delta_run_feed(&c->run, buf, c->out), c->emit, c->emit_ctx);
		}
	}
}

void
sift_col_delta_carry_free(SiftColDeltaCarry *c)
{
	fold_store_free(c->mm);
	sift_col_delta_batch_free(&c->page);
	pfree(c);
}

void
sift_col_delta_carry_end(SiftColDeltaCarry *c)
{
	carry_put(&c->page, c->next, c->out, sift_col_delta_run_feed(&c->run, NULL, c->out), c->emit, c->emit_ctx);
	if (c->page.nentries > 0)
		c->emit(c->emit_ctx, &c->page);
	sift_col_delta_carry_free(c);
}

void
sift_col_delta_compact_carry(const SiftColDeltaCompactPlan *plan, const SiftColDeltaPageSource *src, FullTransactionId next, const SiftColDeltaRemap *remap, SiftColDeltaEmit emit,
							 void *emit_ctx)
{
	SiftColDeltaCarry *c = sift_col_delta_carry_begin(emit, emit_ctx);

	sift_col_delta_carry_feed(c, plan, src, next, remap);
	sift_col_delta_carry_end(c);
}
