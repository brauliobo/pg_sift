/*
 * core/f2/fsm/chain.c - the bitmaps of the metadata slabs of the allocator of format major 2 (core/f2/fsm/fsm.h), the root's and those of the chain of SIFT_PT_FSM_SLABS pages that holds the
 * slabs the root has no room for: a horizon that a long snapshot holds keeps the released metadata pages from maturing, and the slabs grow with the writes until it moves.
 *
 * A page of the chain is in the first slab it holds, claimed with it in one record (block 0, the root, the page before it and the new page), and it leaves the chain with that slab
 * once it holds no other slab and the slab no other page in use. The pages of the chain change only under the exclusive lock of the root, which every writer of a bitmap holds, so a reader that holds
 * the root shared finds the chain the root names. A record registers a page of the chain the first time it changes one of its slabs: the steps that hold the root and the pages of a list
 * have room for one, and what does not fit is taken before the record that names it, or given back after the record that drops it (sift_fsm_slab_mark), so that a crash between the two leaves an
 * orphan for the sweep, never a block with two owners.
 */
#include "core/host.h"
#include "core/limits.h"
#include "core/cachebudget.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"

#include "core/f2/fsm/int.h"
#include "core/page_io.h"

#define CHAINP(page)	((SiftFsmChainPageData *) SiftPageGetData(page))

static SiftFsmSlabTable *
table_of(const SiftFsmSlabDir *d, int p)
{
	return p == 0 ? SLABS(d->page[0]) : &CHAINP(d->page[p])->slabs;
}

void
sift_fsm_slab_page_seal(Page page)
{
	SiftPageSetUsed(page, offsetof(SiftFsmChainPageData, slabs.slab) + CHAINP(page)->slabs.nslabs * sizeof(SiftFsmSlab));
	sift_page_seal(page);
}

static void
check_chain_page(Relation rel, Page page, BlockNumber blk)
{
	const SiftFsmSlabTable *t = &CHAINP(page)->slabs;
	sift_page_expect(rel, page, blk, SIFT_PT_FSM_SLABS, 0, 0);
	if (CHAINP(page)->magic != SIFT_FSM_CHAIN_MAGIC || !sift_page_sum_ok(page) || t->nslabs == 0 || !sift_fsm_slabs_ok(t, SIFT_FSM_CHAIN_SLABS) ||
		blk < t->slab[0].start || blk - t->slab[0].start >= t->slab[0].nblocks ||
		(t->slab[0].free[(blk - t->slab[0].start) / 64] & (UINT64CONST(1) << ((blk - t->slab[0].start) % 64))) != 0)
		SIFT_CORRUPT(rel, "The page of metadata slabs at block %u is damaged.", blk);
}

static bool
has_free(const SiftFsmSlab *s)
{
	for (int w = 0; w < SIFT_FSM_META_SLAB / 64; w++)
		if (s->free[w] != 0)
			return true;
	return false;
}

typedef struct SlabSlot
{
	SiftFsmSlab *slab;
	int			on;
} SlabSlot;

static int
slab_slot_cmp(const void *a, const void *b)
{
	BlockNumber x = ((const SlabSlot *) a)->slab->start,
				y = ((const SlabSlot *) b)->slab->start;

	return x < y ? -1 : x > y;
}

/* Rebuild sorted slab index (ascending base/start) and O(1) free-slab bitmap/min-index. */
static void
index_slabs(SiftFsmSlabDir *d)
{
	uint32		k = 0;
	bool		sorted = true;
	uint32		words;
	d->n = 0;
	for (int p = 0; p < d->npages; p++)
		d->n += table_of(d, p)->nslabs;
	d->slab = repalloc(d->slab, Max(d->n, 1) * sizeof(SiftFsmSlab *));
	d->on = repalloc(d->on, Max(d->n, 1) * sizeof(int));
	for (int p = 0; p < d->npages; p++)
		for (uint32 i = 0; i < table_of(d, p)->nslabs; i++)
		{
			SiftFsmSlab *s = &table_of(d, p)->slab[i];
			if (k > 0 && d->slab[k - 1]->start > s->start)
				sorted = false;
			d->slab[k] = s;
			d->on[k++] = p;
		}
	if (!sorted && d->n > 1)
	{
		/* check-memory: allow one temporary slot per allocator slab during sort */
		SlabSlot   *tmp = palloc((Size) d->n * sizeof(SlabSlot));

		for (uint32 i = 0; i < d->n; i++)
			tmp[i] = (SlabSlot) {d->slab[i], d->on[i]};
		qsort(tmp, d->n, sizeof(SlabSlot), slab_slot_cmp);
		for (uint32 i = 0; i < d->n; i++)
		{
			d->slab[i] = tmp[i].slab;
			d->on[i] = tmp[i].on;
		}
		pfree(tmp);
	}
	words = (d->n + 63) / 64;
	d->has_free_words = words;
	d->has_free_bits = repalloc(d->has_free_bits, Max(words, 1) * sizeof(uint64));
	memset(d->has_free_bits, 0, Max(words, 1) * sizeof(uint64));
	d->lowest_free = -1;
	for (uint32 i = 0; i < d->n; i++)
		if (has_free(d->slab[i]))
		{
			d->has_free_bits[i >> 6] |= UINT64CONST(1) << (i & 63);
			if (d->lowest_free < 0)
				d->lowest_free = (int) i;
		}
}

static void
add_page(SiftFsmSlabDir *d, BlockNumber blk, Page page, bool own)
{
	if (d->npages == d->maxpages)
	{
		d->maxpages *= 2;
		d->blk = repalloc(d->blk, d->maxpages * sizeof(BlockNumber));
		d->page = repalloc(d->page, d->maxpages * sizeof(Page));
		d->own = repalloc(d->own, d->maxpages * sizeof(bool));
	}
	d->blk[d->npages] = blk;
	d->page[d->npages] = page;
	d->own[d->npages++] = own;
}

/* The working copy of the page when the record holds it already */
static Page
registered(const SiftXlog *x, BlockNumber blk)
{
	for (int i = 0; x != NULL && i < x->n; i++)
		if (BufferGetBlockNumber(x->buf[i]) == blk)
			return x->page[i];
	return NULL;
}

static Buffer
read_chain_buf(Relation rel, BlockNumber blk, int mode)
{
	uint32		holdoff = InterruptHoldoffCount;
	Buffer volatile buf = sift_blk_read(rel, blk, mode);

	PG_TRY();
	{
		check_chain_page(rel, BufferGetPage(buf), blk);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, buf);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return buf;
}

static Page
read_copy(Relation rel, BlockNumber blk)
{
	Buffer		buf = read_chain_buf(rel, blk, BUFFER_LOCK_SHARE);
	Page		copy = palloc(BLCKSZ);

	memcpy(copy, BufferGetPage(buf), BLCKSZ);
	UnlockReleaseBuffer(buf);
	return copy;
}

SiftFsmSlabDir
sift_fsm_dir_read(Relation rel, Page root, SiftXlog *x)
{
	SiftFsmSlabDir d = {.rel = rel,.x = x,.lowest_free = -1,.maxpages = 4};

	if (SLABS(root)->nslabs > sift_fsm_root_slabs(root))
		SIFT_CORRUPT(rel, "The allocator root lists %u metadata slabs, more than it holds.", SLABS(root)->nslabs);
	d.blk = palloc(d.maxpages * sizeof(BlockNumber));
	d.page = palloc(d.maxpages * sizeof(Page));
	d.own = palloc(d.maxpages * sizeof(bool));
	d.slab = palloc(sizeof(SiftFsmSlab *));
	d.on = palloc(sizeof(int));
	d.has_free_bits = palloc0(sizeof(uint64));
	add_page(&d, SIFT_FSM_BLKNO, root, false);
	for (BlockNumber blk = SLABS(root)->chain; blk != 0; blk = table_of(&d, d.npages - 1)->chain)
	{
		Page		page = registered(x, blk);

		if ((BlockNumber) d.npages > RelationGetNumberOfBlocks(rel))
			SIFT_CORRUPT(rel, "The chain of metadata slabs loops.");
		add_page(&d, blk, page != NULL ? page : read_copy(rel, blk), page == NULL);
	}
	index_slabs(&d);
	return d;
}

void
sift_fsm_dir_free(SiftFsmSlabDir *d)
{
	for (int p = 0; p < d->npages; p++)
		if (d->own[p])
			pfree(d->page[p]);
	pfree(d->blk);
	pfree(d->page);
	pfree(d->own);
	pfree(d->slab);
	pfree(d->on);
	pfree(d->has_free_bits);
}

/* The table of page p to change: a page of the chain is registered in the record the first time (a directory with no record changes its copies) */
static SiftFsmSlabTable *
writable(SiftFsmSlabDir *d, int p)
{
	if (d->x != NULL && d->own[p])
	{
		Buffer		buf = read_chain_buf(d->rel, d->blk[p], BUFFER_LOCK_EXCLUSIVE);
		Page		old_page = d->page[p];
		SiftFsmSlabTable *old_t = table_of(d, p);
		SiftFsmSlabTable *new_t;

		d->page[p] = sift_xlog_register(d->x, buf, 0);
		d->own[p] = false;
		new_t = table_of(d, p);
		for (uint32 k = 0; k < d->n; k++)
			if (d->on[k] == p)
				d->slab[k] = &new_t->slab[d->slab[k] - old_t->slab];
		pfree(old_page);
	}
	return table_of(d, p);
}

static void
changed(SiftFsmSlabDir *d, int p)
{
	if (p > 0)
		sift_fsm_slab_page_seal(d->page[p]);
}

/* O(log S) binary search over d->slab[0..d->n) sorted by ascending start (base). */
int
sift_fsm_dir_find(const SiftFsmSlabDir *d, BlockNumber blk)
{
	uint32		lo = 0,
				hi = d->n;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		const SiftFsmSlab *s = d->slab[mid];

		if (blk < s->start)
			hi = mid;
		else if (blk >= s->start + s->nblocks)
			lo = mid + 1;
		else
			return (int) mid;
	}
	return -1;
}

bool
sift_fsm_dir_fits(const SiftFsmSlabDir *d, BlockNumber blk)
{
	int			k = sift_fsm_dir_find(d, blk);

	return k < 0 || d->on[k] == 0 || !d->own[d->on[k]] || d->x->n < MAX_GENERIC_XLOG_PAGES;
}

/* The bit of blk in slab k set (free) or cleared, with the count of the root and O(1) free-slab index */
static void
flip(SiftFsmSlabDir *d, int k, BlockNumber blk, bool free)
{
	int			p = d->on[k];
	SiftFsmSlab *s;
	uint64		bit = UINT64CONST(1) << ((blk - d->slab[k]->start) % 64);
	uint64	   *w;

	writable(d, p);
	s = d->slab[k];
	w = &s->free[(blk - s->start) / 64];
	if (free && (*w & bit) != 0)
		SIFT_CORRUPT(d->rel, "Metadata block %u is freed twice.", blk);
	if (!free && (*w & bit) == 0)
		SIFT_CORRUPT(d->rel, "Metadata block %u is taken while in use.", blk);
	*w ^= bit;
	if (free)
	{
		FSMM(d->page[0])->meta_free_count++;
		d->has_free_bits[(uint32) k >> 6] |= UINT64CONST(1) << ((uint32) k & 63);
		if (d->lowest_free < 0 || k < d->lowest_free)
			d->lowest_free = k;
	}
	else
	{
		FSMM(d->page[0])->meta_free_count--;
		if (!has_free(s))
		{
			d->has_free_bits[(uint32) k >> 6] &= ~(UINT64CONST(1) << ((uint32) k & 63));
			if (k == d->lowest_free)
			{
				d->lowest_free = -1;
				for (uint32 word = (uint32) k >> 6; word < d->has_free_words; word++)
					if (d->has_free_bits[word] != 0)
					{
						d->lowest_free = (int) (word * 64 + pg_rightmost_one_pos64(d->has_free_bits[word]));
						break;
					}
			}
		}
	}
	changed(d, p);
}

static int
find_or_corrupt(const SiftFsmSlabDir *d, BlockNumber blk)
{
	int			k = sift_fsm_dir_find(d, blk);

	if (k < 0)
		SIFT_CORRUPT(d->rel, "Block %u is freed or taken as a metadata page and is in no metadata slab.", blk);
	return k;
}

void
sift_fsm_dir_put(SiftFsmSlabDir *d, BlockNumber blk)
{
	flip(d, find_or_corrupt(d, blk), blk, true);
}

void
sift_fsm_dir_claim(SiftFsmSlabDir *d, BlockNumber blk)
{
	flip(d, find_or_corrupt(d, blk), blk, false);
}

/* O(1) lookup of the lowest-base slab with at least one free block, or -1 when all are full. */
static int
lowest_with_free(const SiftFsmSlabDir *d)
{
	return d->lowest_free;
}

/* The lowest free block of the slabs, or InvalidBlockNumber when all are full: the metadata stays at the front of the file, so that the slabs behind it can empty */
BlockNumber
sift_fsm_dir_take(SiftFsmSlabDir *d)
{
	int			low = lowest_with_free(d);
	const SiftFsmSlab *s;

	if (low < 0)
		return InvalidBlockNumber;
	s = d->slab[low];
	for (int w = 0;; w++)
		if (s->free[w] != 0)
		{
			BlockNumber blk = s->start + w * 64 + pg_rightmost_one_pos64(s->free[w]);

			flip(d, low, blk, false);
			return blk;
		}
}

/* A new page of the chain at the first block of the new slab, which it holds, linked behind the last page */
static void
chain_page_new(SiftFsmSlabDir *d, FsmCtx *c, BlockNumber start, uint32 nblocks)
{
	int			last = d->npages - 1;
	Page		page = sift_xlog_register(d->x, sift_blk_new(d->rel, start), GENERIC_XLOG_FULL_IMAGE);
	SiftFsmChainPageData *cp;

	sift_page_init_part(page, SIFT_PT_FSM_SLABS, 0, 0);
	cp = CHAINP(page);
	cp->magic = SIFT_FSM_CHAIN_MAGIC;
	cp->slabs.nslabs = 1;
	sift_fsm_slab_init(&cp->slabs.slab[0], start, nblocks);
	cp->slabs.slab[0].free[0] &= ~UINT64CONST(1);
	sift_fsm_slab_page_seal(page);
	writable(d, last)->chain = start;
	changed(d, last);
	if (last == 0)
		sift_fsm_set_chain_flag(c, d->x, true);
	FSMM(d->page[0])->meta_free_count += nblocks - 1;
	add_page(d, start, page, false);
}

/* A new slab: in the root while it has room, else in the first page of the chain that has, else in a new page of the chain */
void
sift_fsm_dir_add(SiftFsmSlabDir *d, FsmCtx *c, BlockNumber start, uint32 nblocks)
{
	int			p = 1;

	if (SLABS(d->page[0])->nslabs < sift_limit(fsm_root_slabs, SIFT_FSM_ROOT_SLABS))
		sift_fsm_slab_add(d->page[0], start, nblocks);
	else
	{
		++*sift_fsm_chain_stamp(d->page[0]);
		while (p < d->npages && table_of(d, p)->nslabs >= sift_limit(fsm_chain_slabs, SIFT_FSM_CHAIN_SLABS))
			p++;
		if (p == d->npages)
			chain_page_new(d, c, start, nblocks);
		else
		{
			sift_fsm_slab_insert(writable(d, p), start, nblocks);
			FSMM(d->page[0])->meta_free_count += nblocks;
			changed(d, p);
		}
	}
	index_slabs(d);
}

bool
sift_fsm_spill_root_slab(FsmCtx *c, SiftXlog *x, Page root, uint32 capacity)
{
	SiftFsmSlabTable *t = SLABS(root);
	SiftFsmSlabDir d;
	uint32		at;
	Page		page;

	if (t->nslabs <= capacity)
		return true;
	d = sift_fsm_dir_read(c->rel, root, x);
	at = t->nslabs - 1;
	for (int p = 1; p < d.npages; p++)
		if (table_of(&d, p)->nslabs < SIFT_FSM_CHAIN_SLABS)
		{
			SiftFsmSlab slab = t->slab[at];

			*sift_fsm_slab_insert(writable(&d, p), slab.start, slab.nblocks) = slab;
			changed(&d, p);
			goto moved;
		}

	while (at > 0 && (t->slab[at].free[0] & 1) == 0)
		at--;
	if (at == 0)
	{
		sift_fsm_dir_free(&d);
		return false;
	}
	{
		SiftFsmSlab *slab = &t->slab[at];
		BlockNumber blk = slab->start;

		sift_fsm_dir_claim(&d, blk);
		page = sift_xlog_register(x, sift_blk_new(c->rel, blk), GENERIC_XLOG_FULL_IMAGE);
		sift_page_init_part(page, SIFT_PT_FSM_SLABS, 0, 0);
		CHAINP(page)->magic = SIFT_FSM_CHAIN_MAGIC;
		CHAINP(page)->slabs.nslabs = 1;
		CHAINP(page)->slabs.slab[0] = *slab;
		CHAINP(page)->slabs.chain = t->chain;
		t->chain = blk;
		sift_fsm_slab_page_seal(page);
		sift_fsm_set_chain_flag(c, x, true);
	}
moved:
	sift_fsm_dir_free(&d);
	memmove(&t->slab[at], &t->slab[at + 1], (t->nslabs - at - 1) * sizeof(SiftFsmSlab));
	memset(&t->slab[--t->nslabs], 0, sizeof(SiftFsmSlab));
	++*sift_fsm_chain_stamp(root);
	return true;
}

typedef struct SlabAddress
{
	BlockNumber start;
	BlockNumber end;
	BlockNumber owner;
} SlabAddress;

typedef struct SlabMemo
{
	RelFileLocator locator;
	BlockNumber head;
	uint64		stamp;
	BlockNumber with_free;
	SlabAddress *at;
	int			n;
} SlabMemo;

static HTAB *chain_memos;
static MemoryContext chain_memo_context;
static uint64 chain_memo_tick;

static uint64
memo_oldest(void *ctx pg_attribute_unused())
{
	return chain_memos != NULL ? chain_memo_tick : PG_UINT64_MAX;
}

static bool
memo_evict(void *ctx pg_attribute_unused())
{
	if (chain_memos == NULL)
		return false;
	sift_cache_delete_context(chain_memo_context);
	chain_memos = NULL;
	return true;
}

static const SiftCacheKind memo_kind = {"metadata_slab_bounds", memo_oldest, memo_evict, NULL};

void
sift_fsm_chain_memo_forget(const RelFileLocator *loc)
{
	SlabMemo   *memo = chain_memos != NULL ? hash_search(chain_memos, loc, HASH_REMOVE, NULL) : NULL;
	if (memo != NULL && memo->at != NULL)
		pfree(memo->at);
}

static void
memo_create(void)
{
	static bool registered_kind;
	HASHCTL		ctl = {.keysize = sizeof(RelFileLocator),.entrysize = sizeof(SlabMemo)};

	if (!registered_kind)
	{
		sift_cache_register(&memo_kind);
		registered_kind = true;
	}
	ctl.hcxt = chain_memo_context = sift_cache_create_context("sift cache metadata slab bounds");
	chain_memos = hash_create("sift metadata slab bounds", 32, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
}

static SlabMemo *
memo_refresh(Relation rel, Page root, SiftXlog *x, SlabMemo *scratch)
{
	/* v3 keeps this stamp past pd_lower, in the checksummed tail; a legacy root stores slabs there */
	uint64		stamp = 0;
	BlockNumber head = SLABS(root)->chain;
	SlabMemo   *memo = chain_memos != NULL ? hash_search(chain_memos, &rel->rd_locator, HASH_FIND, NULL) : NULL;
	SiftFsmSlabDir d;
	int			n;
	Size		bytes;

	if (sift_fsm_root_v2(root) || SiftPageGetUsed(root) == SIFT_PAGE_PAYLOAD)
		stamp = *sift_fsm_chain_stamp(root);

	if (memo != NULL && memo->stamp == stamp && memo->head == head)
	{
		chain_memo_tick = sift_cache_tick();
		return memo;
	}
	d = sift_fsm_dir_read(rel, root, x);
	n = d.n - SLABS(root)->nslabs;
	bytes = mul_size(Max(n, 1), sizeof(SlabAddress));
	/* check-memory: allow one address per allocator slab */
	*scratch = (SlabMemo) {.locator = rel->rd_locator,.stamp = stamp,.head = head,.at = palloc(bytes),.n = n};
	{
		int			k = 0;

		for (uint32 i = 0; i < d.n; i++)
			if (d.on[i] > 0)
			{
				const SiftFsmSlab *slab = d.slab[i];

				scratch->at[k++] = (SlabAddress) {slab->start, slab->start + slab->nblocks, d.blk[d.on[i]]};
			}
		Assert(k == n);
	}
	sift_fsm_dir_free(&d);
	if (sift_cache_room(bytes + 8192))
	{
		bool		found;
		SlabAddress *addresses;

		if (chain_memos == NULL)
			memo_create();
		addresses = MemoryContextAlloc(chain_memo_context, bytes);
		memcpy(addresses, scratch->at, bytes);
		memo = hash_search(chain_memos, &rel->rd_locator, HASH_ENTER, &found);
		if (found)
			pfree(memo->at);
		*memo = *scratch;
		memo->at = addresses;
		chain_memo_tick = sift_cache_tick();
		if (sift_cache_commit())
			return memo;
		(void) memo_evict(NULL);
	}
	return scratch;
}

static int
table_find(const SiftFsmSlabTable *t, BlockNumber blk)
{
	int			lo = 1,
				hi = t->nslabs;

	if (t->nslabs != 0 && blk >= t->slab[0].start && blk < t->slab[0].start + t->slab[0].nblocks)
		return 0;
	while (lo < hi)
	{
		int			mid = lo + (hi - lo) / 2;
		const SiftFsmSlab *slab = &t->slab[mid];

		if (blk < slab->start)
			hi = mid;
		else if (blk >= slab->start + slab->nblocks)
			lo = mid + 1;
		else
			return mid;
	}
	return -1;
}

static BlockNumber
slab_owner(Relation rel, Page root, SiftXlog *x, BlockNumber blk)
{
	int			lo = 0,
				hi;
	SlabMemo	scratch = {0};
	SlabMemo   *memo;
	BlockNumber owner = InvalidBlockNumber;

	if (table_find(SLABS(root), blk) >= 0)
		return SIFT_FSM_BLKNO;
	if (SLABS(root)->chain == 0)
		return InvalidBlockNumber;
	memo = memo_refresh(rel, root, x, &scratch);
	hi = memo->n;
	while (lo < hi)
	{
		int			mid = lo + (hi - lo) / 2;
		const SlabAddress *a = &memo->at[mid];

		if (blk < a->start)
			hi = mid;
		else if (blk >= a->end)
			lo = mid + 1;
		else
		{
			owner = a->owner;
			break;
		}
	}
	if (scratch.at != NULL)
		pfree(scratch.at);
	return owner;
}

bool
sift_fsm_slab_contains_in(Relation rel, Page root, SiftXlog *x, BlockNumber blk)
{
	return BlockNumberIsValid(slab_owner(rel, root, x, blk));
}

static Page
chain_lock(Relation rel, SiftXlog *x, BlockNumber blk, Buffer *buf)
{
	Page		page = registered(x, blk);

	*buf = InvalidBuffer;
	if (page == NULL)
	{
		*buf = read_chain_buf(rel, blk, BUFFER_LOCK_EXCLUSIVE);
		page = BufferGetPage(*buf);
	}
	return page;
}

static int
first_free(const SiftFsmSlabTable *t)
{
	for (uint32 k = 0; k < t->nslabs; k++)
		if (has_free(&t->slab[k]))
			return k;
	return -1;
}

static SiftFsmSlab *
chain_pick(Relation rel, SiftXlog *x, SlabMemo *memo, BlockNumber blk, Page *page, BlockNumber *next)
{
	Buffer		buf;
	Page		p = chain_lock(rel, x, blk, &buf);
	int			at = first_free(&CHAINP(p)->slabs);

	*next = CHAINP(p)->slabs.chain;
	if (at >= 0)
	{
		*page = BufferIsValid(buf) ? sift_xlog_register(x, buf, 0) : p;
		memo->with_free = blk;
		return &CHAINP(*page)->slabs.slab[at];
	}
	if (BufferIsValid(buf))
		UnlockReleaseBuffer(buf);
	return NULL;
}

SiftFsmSlab *
sift_fsm_slab_pick(Relation rel, SiftXlog *x, Page root, Page *page)
{
	int			at = first_free(SLABS(root));
	BlockNumber head = SLABS(root)->chain;
	BlockNumber skip, next, skip_next = 0;
	SiftFsmSlab *slab = NULL;
	SlabMemo	scratch = {0};
	SlabMemo   *memo;

	*page = root;
	if (at >= 0)
		return &SLABS(root)->slab[at];
	if (head == 0 || FSMM(root)->meta_free_count == 0)
		return NULL;
	memo = memo_refresh(rel, root, x, &scratch);
	skip = memo->with_free;
	if (skip != 0)
		slab = chain_pick(rel, x, memo, skip, page, &skip_next);
	for (BlockNumber blk = head; slab == NULL && blk != 0; blk = next)
	{
		if (blk == skip)
		{
			next = skip_next;
			continue;
		}
		slab = chain_pick(rel, x, memo, blk, page, &next);
	}
	if (scratch.at != NULL)
		pfree(scratch.at);
	if (slab == NULL)
		SIFT_CORRUPT(rel, "The allocator counts free metadata blocks but no slab has one.");
	return slab;
}

BlockNumber
sift_fsm_slab_take(Relation rel, SiftXlog *x, Page root)
{
	BlockNumber blk = InvalidBlockNumber;
	uint32		mask;

	sift_fsm_slab_take_window(rel, x, root, 1, &blk, &mask);
	return blk;
}

static void
slab_set(Relation rel, SiftXlog *x, Page root, BlockNumber owner, BlockNumber blk, bool free)
{
	Page		page = root;
	SiftFsmSlabTable *t = SLABS(root);
	int			at;
	uint32		off;
	uint64		bit;

	if (owner == InvalidBlockNumber)
		SIFT_CORRUPT(rel, "Block %u is outside the metadata slabs.", blk);
	if (owner != SIFT_FSM_BLKNO)
	{
		Buffer		buf;

		page = chain_lock(rel, x, owner, &buf);
		if (BufferIsValid(buf))
			page = sift_xlog_register(x, buf, 0);
		t = &CHAINP(page)->slabs;
	}
	at = table_find(t, blk);
	if (at < 0)
		SIFT_CORRUPT(rel, "Block %u is outside its metadata slab.", blk);
	off = blk - t->slab[at].start;
	bit = UINT64CONST(1) << (off % 64);
	if (((t->slab[at].free[off / 64] & bit) != 0) == free)
		SIFT_CORRUPT(rel, "Block %u is already %s in the metadata slabs.", blk, free ? "free" : "in use");
	t->slab[at].free[off / 64] ^= bit;
	FSMM(root)->meta_free_count += free ? 1 : -1;
	if (page != root)
		sift_fsm_slab_page_seal(page);
}

bool
sift_fsm_slab_can_put(Relation rel, Page root, SiftXlog *x, BlockNumber blk)
{
	BlockNumber owner = slab_owner(rel, root, x, blk);

	return owner == SIFT_FSM_BLKNO || registered(x, owner) != NULL || x->n < MAX_GENERIC_XLOG_PAGES;
}

void
sift_fsm_slab_put(Relation rel, SiftXlog *x, Page root, BlockNumber blk)
{
	slab_set(rel, x, root, slab_owner(rel, root, x, blk), blk, true);
}

static pg_noinline int
slab_mark_step(Relation rel, SiftXlog *x, const BlockNumber *blk, int n, bool free, uint32 holdoff)
{
	int			done = 0;

	PG_TRY();
	{
		Page		root;

		*x = sift_xlog_start(rel);
		root = sift_xlog_register(x, sift_fsm_lock_root(rel), 0);
		for (; done < n; done++)
		{
			BlockNumber owner = slab_owner(rel, root, x, blk[done]);

			if (owner != SIFT_FSM_BLKNO && x->n == MAX_GENERIC_XLOG_PAGES && registered(x, owner) == NULL)
				break;
			slab_set(rel, x, root, owner, blk[done], free);
		}
		sift_fsm_root_seal(root);
		sift_xlog_done(x);
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(x, holdoff, InvalidBuffer);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return done;
}

void
sift_fsm_slab_mark(Relation rel, const BlockNumber *blk, int n, bool free)
{
	while (n > 0)
	{
		SiftXlog	x = {0};
		int			done = slab_mark_step(rel, &x, blk, n, free, InterruptHoldoffCount);

		blk += done;
		n -= done;
	}
}

/* Every block of the slab free: the words of its bitmap, the last one cut to the blocks it has */
static bool
all_free(const SiftFsmSlab *s)
{
	for (uint32 w = 0; w * 64 < s->nblocks; w++)
	{
		uint32		bits = Min(s->nblocks - w * 64, 64);
		uint64		want = bits == 64 ? ~UINT64CONST(0) : (UINT64CONST(1) << bits) - 1;

		if ((s->free[w] & want) != want)
			return false;
	}
	return true;
}

/* The slab is the only one of its page of the chain and holds no page but that one */
static bool
lone_host(const SiftFsmSlabDir *d, int k)
{
	return d->on[k] > 0 && table_of(d, d->on[k])->nslabs == 1 && sift_fsm_slab_used(d->slab[k]) == 1;
}

static bool
slab_can_drop(const SiftFsmSlabDir *d, int k, BlockNumber hw, uint32 meta_free, uint32 reserve)
{
	bool		lone = lone_host(d, k);
	const SiftFsmSlab *s = d->slab[k];
	uint32		loss;
	uint32		need;

	if (!all_free(s) && !lone)
		return false;
	loss = lone ? s->nblocks - 1 : s->nblocks;
	need = s->start + s->nblocks == hw ? 0 : (uint32) pg_popcount32(s->nblocks);
	return meta_free >= loss + need + reserve;
}

static int
empty_slab(const SiftFsmSlabDir *d, BlockNumber hw, bool truncating)
{
	uint32		meta_free = FSMM(d->page[0])->meta_free_count;
	int			top = (int) d->n - 1;
	uint32		reserve;

	if (d->n <= SIFT_FSM_KEEP_SLABS)
		return -1;
	if (truncating)
	{
		/* The tail needs no free-list insertion, and repacking can free the pages of the lists it removes. */
		const SiftFsmSlab *s = d->slab[top];

		return s->start + s->nblocks == hw &&
			slab_can_drop(d, top, hw, meta_free, SIFT_FSM_REHOME_SLACK) ? top : -1;
	}
	reserve = sift_fsm_meta_reserve(d->n - 1);
	for (int k = top; k >= 0; k--)
		if (d->on[k] > 0 && slab_can_drop(d, k, hw, meta_free, reserve))
			return k;
	for (int k = top; k >= SIFT_FSM_KEEP_SLABS; k--)
		if (d->on[k] == 0 && slab_can_drop(d, k, hw, meta_free, reserve))
			return k;
	return -1;
}

/* Slab k leaves its page, or the chain loses the page it is the lone slab of */
static void
drop_slab(SiftFsmSlabDir *d, FsmCtx *c, int k)
{
	int			p = d->on[k];
	SiftFsmMetaPageData *m = FSMM(d->page[0]);

	if (p > 0)
		++*sift_fsm_chain_stamp(d->page[0]);
	if (lone_host(d, k))
	{
		BlockNumber next = table_of(d, p)->chain;

		m->meta_free_count -= d->slab[k]->nblocks - 1;
		writable(d, p - 1)->chain = next;
		changed(d, p - 1);
		if (SLABS(d->page[0])->chain == 0)
			sift_fsm_set_chain_flag(c, d->x, false);
	}
	else
	{
		SiftFsmSlabTable *t = writable(d, p);
		uint32		at = d->slab[k] - t->slab;

		m->meta_free_count -= t->slab[at].nblocks;
		memmove(&t->slab[at], &t->slab[at + 1], (t->nslabs - at - 1) * sizeof(SiftFsmSlab));
		memset(&t->slab[--t->nslabs], 0, sizeof(SiftFsmSlab));
		changed(d, p);
	}
}

/*
 * The slab leaves the directory in one record and its blocks join the lists of the data zone in the next: a crash between the two leaves blocks that belong to no list and no part, which the orphan
 * sweep finds, never a block with two owners (the order of fsm.c for every step that moves an extent).
 */
static pg_noinline uint32
recycle_empty_step(FsmCtx *c, SiftXlog *x, uint32 n, uint32 *max, bool truncating, uint32 holdoff)
{
	uint32		got = 0;

	PG_TRY();
	{
		Page		root;
		SiftFsmSlabDir d;
		BlockNumber hw = sift_fsm_high_water(c);
		int			victim;
		SiftFsmExtent gone;
		bool		at_end;

		*x = sift_xlog_start(c->rel);
		(void) sift_xlog_register(x, c->buf0, 0);
		root = sift_xlog_register(x, sift_fsm_lock_root(c->rel), 0);
		d = sift_fsm_dir_read(c->rel, root, x);
		if (n == 0)
			*max = Min(*max, d.n);
		victim = empty_slab(&d, hw, truncating);
		if (victim < 0)
		{
			sift_fsm_dir_free(&d);
			sift_fsm_xlog_abort_own(c, x);
			got = PG_UINT32_MAX;
		}
		else
		{
			gone = (SiftFsmExtent) {.start = d.slab[victim]->start,.nblocks = d.slab[victim]->nblocks,.safexid = InvalidFullTransactionId};
			drop_slab(&d, c, victim);
			sift_fsm_dir_free(&d);
			sift_fsm_root_seal(root);
			at_end = gone.start + gone.nblocks == hw;
			if (at_end)
				sift_fsm_set_high_water(c, x, gone.start);
			sift_fsm_xlog_done(c, x);
			if (!at_end)
				sift_fsm_push_free_run(c, gone.start, gone.nblocks);
			got = gone.nblocks;
		}
	}
	PG_CATCH();
	{
		sift_fsm_xlog_catch(c, x, holdoff);
		PG_RE_THROW();
	}
	PG_END_TRY();
	return got;
}

static uint32
recycle_slabs(FsmCtx *c, uint32 limit, bool truncating)
{
	uint32		returned = 0;
	uint32		max = limit;

	for (uint32 n = 0; n < max; n++)
	{
		SiftXlog	x = {0};
		uint32		got = recycle_empty_step(c, &x, n, &max, truncating, InterruptHoldoffCount);

		if (got == PG_UINT32_MAX)
			return returned;
		returned += got;
	}
	return returned;
}

uint32 sift_fsm_recycle_empty_slabs(FsmCtx *c, uint32 limit) { return recycle_slabs(c, limit, false); }
void sift_fsm_recycle_tail_slabs(FsmCtx *c) { (void) recycle_slabs(c, PG_UINT32_MAX, true); }
