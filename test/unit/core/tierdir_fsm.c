/*
 * test/unit/core/tierdir_fsm.c - unit tests for:
 *   T3-3:  CoW tree tier directory (O(log N) pages/commit, exact roundtrip,
 *          live-block accounting, dynamic SIFT_TIER_BATCH scaling).
 *   T3-17a: Sorted FSM slab directory (O(log S) binary search by base +
 *           O(1) lowest_with_free lookup + reclaim correctness).
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/tier/host.h"
#include "core/f2/tier.c"
#undef TDIR
#include "core/f2/manifest/tierdir.c"
#include "core/f2/fsm/chain.c"
#include "core/f2/fsm/slab_reclaim.c"
#include "core/f2/fsm/slab.c"

/* In-memory page store shared by tierdir and FSM tests */
#define STORE_PAGES 65536
char	   *BufferBlocks;
static BlockNumber next_alloc_blk = 10;
static int	page_reads;
static int	page_writes;
static uint64 next_gen_seq = 100;

int			max_standby_streaming_delay = 0;
bool		sift_fsm_meta_move_active(Relation rel) { return false; }

static void
store_reset(void)
{
	if (BufferBlocks == NULL)
	{
		BufferBlocks = malloc((Size) STORE_PAGES * BLCKSZ);
		SIFT_CHECK(BufferBlocks != NULL);
	}
	memset(BufferBlocks, 0, (Size) STORE_PAGES * BLCKSZ);
	next_alloc_blk = 10;
	page_reads = 0;
	page_writes = 0;
	next_gen_seq = 100;
}

static char *
store_page(BlockNumber blk)
{
	SIFT_CHECK(blk < STORE_PAGES);
	return BufferBlocks + (Size) blk * BLCKSZ;
}

void
PageInit(Page page, Size pageSize, Size specialSize)
{
	PageHeader	p = (PageHeader) page;

	memset(p, 0, pageSize);
	p->pd_lower = SizeOfPageHeaderData;
	p->pd_upper = (uint16) (pageSize - specialSize);
	p->pd_special = (uint16) (pageSize - specialSize);
	PageSetPageSizeAndVersion(page, pageSize, PG_PAGE_LAYOUT_VERSION);
}

TimestampTz
GetCurrentTimestamp(void)
{
	return 1000000;
}

const char *
sift_index_ident(Relation index)
{
	return "unit_idx";
}

void
sift_page_init_part(Page page, SiftPageType type, uint64 gen, uint32 part_id)
{
	memset(page, 0, BLCKSZ);
	PageInit(page, BLCKSZ, sizeof(SiftPageOpaqueData));
	SiftPageGetOpaque(page)->type = type;
	SiftPageGetOpaque(page)->part_id = part_id;
	SiftPageGetOpaque(page)->gen = gen;
}

void
sift_page_seal(Page page)
{
}

bool
sift_page_sum_ok(const Page page)
{
	return true;
}

void
sift_page_expect(Relation rel, Page page, BlockNumber blk, SiftPageType type, uint64 gen, uint32 part_id)
{
	const SiftPageOpaqueData *o = SiftPageGetOpaque(page);

	if (o->type != type || (part_id != SIFT_PART_ID_ANY && o->part_id != part_id) ||
		(gen != 0 && o->gen != gen) || o->flags != 0)
		SIFT_CORRUPT(rel, "Block %u unexpected page type/gen.", blk);
}

void
sift_mf_blk_add(BlkVec *b, BlockNumber blk)
{
	if (b->n == b->max)
	{
		b->max = Max(16, b->max * 2);
		b->v = b->v ? repalloc(b->v, b->max * sizeof(BlockNumber)) : palloc(b->max * sizeof(BlockNumber));
	}
	b->v[b->n++] = blk;
}

Page
sift_mf_read_page(Relation rel, BlockNumber blk, SiftPageType type, uint32 magic, uint64 gen, uint32 part_id, int *pages)
{
	Buffer		buf = sift_blk_read(rel, blk, BUFFER_LOCK_SHARE);
	Page		copy = palloc(BLCKSZ);

	memcpy(copy, BufferGetPage(buf), BLCKSZ);
	UnlockReleaseBuffer(buf);
	sift_page_expect(rel, copy, blk, type, gen, part_id);
	if (*(uint32 *) SiftPageGetData(copy) != magic || !sift_page_sum_ok(copy))
		SIFT_CORRUPT(rel, "Block %u magic/sum mismatch.", blk);
	if (pages != NULL)
		(*pages)++;
	return copy;
}

BlockNumber
sift_mf_new_page_blk(Relation rel, BlkVec *created)
{
	BlockNumber blk = next_alloc_blk++;

	SIFT_CHECK(blk < STORE_PAGES);
	sift_mf_blk_add(created, blk);
	return blk;
}

Page
sift_newlog_page(SiftNewPageLog *log, BlockNumber blk)
{
	page_writes++;
	return store_page(blk);
}

void
sift_mf_write_image(Relation rel, BlockNumber blk, const char *image)
{
	memcpy(store_page(blk), image, BLCKSZ);
	page_writes++;
}

void
sift_newlog_end(SiftNewPageLog *log)
{
}

void
sift_xlog_catch_release(SiftXlog *x, uint32 holdoff, Buffer extra)
{
}

uint64
sift_manifest_new_gen(Relation rel, uint32 n)
{
	uint64		g = next_gen_seq;

	next_gen_seq += n;
	return g;
}

Buffer
sift_blk_read(Relation rel, BlockNumber blk, int lockmode)
{
	SIFT_CHECK(blk < STORE_PAGES);
	page_reads++;
	return (Buffer) (blk + 1);
}

void
UnlockReleaseBuffer(Buffer buf)
{
}

BlockNumber
RelationGetNumberOfBlocksInFork(Relation rel, ForkNumber fork)
{
	return STORE_PAGES;
}

Page
GenericXLogRegisterBuffer(GenericXLogState *state, Buffer buffer, int flags)
{
	(void) state;
	(void) flags;
	return BufferGetPage(buffer);
}

/* ---- T3-3: CoW tree tierdir + dynamic SIFT_TIER_BATCH ---- */

static SiftTierPartRef
make_ref(uint64 gen, uint32 part_id, uint64 byte_len)
{
	SiftTierPartRef r = {0};

	r.part_gen = gen;
	r.part_id = part_id;
	r.flags = SIFT_TIER_REMOTE_ONLY;
	r.byte_len = byte_len;
	r.header_len = 128;
	r.stream_crc32c = (uint32) (gen * 2654435761U);
	r.obj_hash[0] = gen ^ UINT64CONST(0x1122334455667788);
	r.obj_hash[1] = (gen << 7) ^ UINT64CONST(0x8877665544332211);
	r.policy_id = 1;
	r.rel_number = 42;
	r.tiered_at = 1000000 + (int64) gen;
	return r;
}

static int
blk_cmp(const void *a, const void *b)
{
	BlockNumber x = *(const BlockNumber *) a;
	BlockNumber y = *(const BlockNumber *) b;

	return x < y ? -1 : x > y;
}

static void
apply_tier_commit(SiftColMetaPageData *meta, const SiftManifestEdit *e,
				  const uint64 *expire_gens, int nexpire,
				  int *out_created, int *out_old, int *out_pages)
{
	Tree		t = {.meta = *meta};
	Change		ch = {0};
	BlkVec		created = {0};

	sift_mf_build_tier(NULL, &t, &ch, e, expire_gens, nexpire, &created);
	if (ch.set_tier)
	{
		sift_mf_apply_tier(meta, &ch);
		meta->manifest_version++;
	}
	if (out_created != NULL)
		*out_created = created.n;
	if (out_old != NULL)
		*out_old = ch.old.n;
	if (out_pages != NULL)
		*out_pages = t.pages;
	if (created.v != NULL)
		pfree(created.v);
	if (ch.old.v != NULL)
		pfree(ch.old.v);
}

static void
run_tierdir_cow(void *arg)
{
	enum { N = 4200 };			/* 50 full leaf pages (4200 / 84 = 50) */
	SiftColMetaPageData meta = {
		.tier_dir_blk = InvalidBlockNumber,
		.ntier_parts = 0,
		.tier_dir_gen = 0,
		.manifest_version = 1
	};
	SiftTierPartRef *init_refs = palloc(N * sizeof(SiftTierPartRef));
	SiftTierPartRef *read_back;
	SiftManifestEdit e = {0};
	int			nread = 0, nblocks = 0;
	int			ncreated = 0, nold = 0, npages = 0;
	BlockNumber *blks_before, *blks_after;
	int			nb_before = 0, nb_after = 0;

	(void) arg;
	store_reset();

	/* Populate N = 4,200 refs in ascending even part_gens (2, 4, ..., 8400) */
	for (int i = 0; i < N; i++)
		init_refs[i] = make_ref((uint64) (i + 1) * 2, (uint32) (i % 16) + 1, 4096 + (uint64) i);
	e.set_tier = init_refs;
	e.nset_tier = N;
	apply_tier_commit(&meta, &e, NULL, 0, &ncreated, &nold, &npages);
	SIFT_CHECK(meta.ntier_parts == N);
	SIFT_CHECK(meta.tier_dir_blk != InvalidBlockNumber);

	/* Roundtrip check of initial bulk build */
	read_back = sift_manifest_read_tier(NULL, &meta, &nread);
	SIFT_CHECKF(nread == N, "initial read_tier got %d, want %d", nread, N);
	SIFT_CHECK(memcmp(read_back, init_refs, N * sizeof(SiftTierPartRef)) == 0);
	pfree(read_back);

	/* 1. Single-entry update in middle of 4,200-ref directory: must be O(log N) pages! */
	{
		SiftTierPartRef upd = make_ref(4200, 9, 999999);
		SiftManifestEdit e1 = {.set_tier = &upd, .nset_tier = 1};

		blks_before = sift_manifest_tier_blocks(NULL, &meta, &nb_before);
		page_reads = 0;
		page_writes = 0;
		apply_tier_commit(&meta, &e1, NULL, 0, &ncreated, &nold, &npages);
		SIFT_CHECKF(ncreated <= 6,
					"single-entry update wrote %d pages (expected O(log N) <= 6, not O(N)=50)", ncreated);
		SIFT_CHECKF(nold <= 6,
					"single-entry update retired %d old pages (expected O(log N) <= 6)", nold);
		SIFT_CHECKF(page_writes <= 6,
					"single-entry update logged %d page writes (expected <= 6)", page_writes);
		SIFT_CHECKF(page_reads <= 10,
					"single-entry update read %d pages (expected O(log N) <= 10)", page_reads);
		SIFT_CHECK(meta.ntier_parts == N);

		init_refs[2099] = upd;
		read_back = sift_manifest_read_tier(NULL, &meta, &nread);
		SIFT_CHECK(nread == N);
		SIFT_CHECK(memcmp(read_back, init_refs, N * sizeof(SiftTierPartRef)) == 0);
		pfree(read_back);

		/* Verify untouched blocks are reused between commits */
		blks_after = sift_manifest_tier_blocks(NULL, &meta, &nb_after);
		qsort(blks_before, nb_before, sizeof(BlockNumber), blk_cmp);
		qsort(blks_after, nb_after, sizeof(BlockNumber), blk_cmp);
		{
			int shared = 0, i = 0, j = 0;

			while (i < nb_before && j < nb_after)
			{
				if (blks_before[i] == blks_after[j])
				{
					shared++;
					i++;
					j++;
				}
				else if (blks_before[i] < blks_after[j])
					i++;
				else
					j++;
			}
			SIFT_CHECKF(shared >= 45, "CoW tree should share >= 45 untouched leaves (shared=%d)", shared);
		}
		pfree(blks_before);
		pfree(blks_after);
	}

	/* 2. Single-entry insert (forces leaf split): still O(log N) pages */
	{
		SiftTierPartRef ins = make_ref(4201, 3, 77777);
		SiftManifestEdit e2 = {.set_tier = &ins, .nset_tier = 1};

		page_reads = 0;
		page_writes = 0;
		apply_tier_commit(&meta, &e2, NULL, 0, &ncreated, &nold, &npages);
		SIFT_CHECKF(ncreated <= 6, "single-entry insert wrote %d pages (expected <= 6)", ncreated);
		SIFT_CHECKF(nold <= 6, "single-entry insert retired %d pages (expected <= 6)", nold);
		SIFT_CHECK(meta.ntier_parts == N + 1);
		read_back = sift_manifest_read_tier(NULL, &meta, &nread);
		SIFT_CHECK(nread == N + 1);
		SIFT_CHECK(sift_tier_refs_find(read_back, nread, 4201) != NULL);
		SIFT_CHECK(sift_tier_refs_find(read_back, nread, 4201)->byte_len == 77777);
		pfree(read_back);
	}

	/* 3. Expire + drop single entry: O(log N) pages + exact roundtrip */
	{
		uint64		exp = 4201;
		SiftManifestEdit e3 = {0};

		page_reads = 0;
		page_writes = 0;
		apply_tier_commit(&meta, &e3, &exp, 1, &ncreated, &nold, &npages);
		SIFT_CHECKF(ncreated <= 6, "single expire wrote %d pages (expected <= 6)", ncreated);
		read_back = sift_manifest_read_tier(NULL, &meta, &nread);
		SIFT_CHECK(nread == N + 1);
		SIFT_CHECK((sift_tier_refs_find(read_back, nread, 4201)->flags & SIFT_TIER_DELETE_PENDING) != 0);
		pfree(read_back);

		e3.drop_tier_gens = &exp;
		e3.ndrop_tier = 1;
		page_reads = 0;
		page_writes = 0;
		apply_tier_commit(&meta, &e3, NULL, 0, &ncreated, &nold, &npages);
		SIFT_CHECKF(ncreated <= 6, "single drop wrote %d pages (expected <= 6)", ncreated);
		SIFT_CHECK(meta.ntier_parts == N);
		read_back = sift_manifest_read_tier(NULL, &meta, &nread);
		SIFT_CHECK(nread == N);
		SIFT_CHECK(memcmp(read_back, init_refs, N * sizeof(SiftTierPartRef)) == 0);
		pfree(read_back);
	}

	/* 4. No-op update (identical ref): writes 0 pages, retires 0 pages */
	{
		SiftTierPartRef same = init_refs[100];
		SiftManifestEdit e4 = {.set_tier = &same, .nset_tier = 1};
		uint64		gen_before = meta.tier_dir_gen;

		page_writes = 0;
		apply_tier_commit(&meta, &e4, NULL, 0, &ncreated, &nold, &npages);
		SIFT_CHECK(ncreated == 0 && nold == 0 && page_writes == 0);
		SIFT_CHECK(meta.tier_dir_gen == gen_before);
	}

	/* 5. Drop + re-add same part_gen in one edit succeeds and updates ref */
	{
		uint64		drop_g = 4200;
		SiftTierPartRef repl = make_ref(4200, 12, 123456);
		SiftManifestEdit e4b = {.set_tier = &repl, .nset_tier = 1, .drop_tier_gens = &drop_g, .ndrop_tier = 1};

		apply_tier_commit(&meta, &e4b, NULL, 0, &ncreated, &nold, &npages);
		SIFT_CHECK(ncreated <= 6 && nold <= 6 && meta.ntier_parts == N);
		init_refs[2099] = repl;
		read_back = sift_manifest_read_tier(NULL, &meta, &nread);
		SIFT_CHECK(nread == N && memcmp(read_back, init_refs, N * sizeof(SiftTierPartRef)) == 0);
		pfree(read_back);
	}

	/* 6. Drop all entries cleanly empties the directory */
	{
		uint64	   *all_gens = palloc(N * sizeof(uint64));
		SiftManifestEdit e5 = {.drop_tier_gens = all_gens, .ndrop_tier = N};

		for (int i = 0; i < N; i++)
			all_gens[i] = init_refs[i].part_gen;
		apply_tier_commit(&meta, &e5, NULL, 0, &ncreated, &nold, &npages);
		SIFT_CHECK(meta.ntier_parts == 0 && meta.tier_dir_blk == InvalidBlockNumber);
		SIFT_CHECK(ncreated == 0);
		blks_after = sift_manifest_tier_blocks(NULL, &meta, &nblocks);
		SIFT_CHECK(nblocks == 0 && blks_after == NULL);
		pfree(all_gens);
	}

	/* 7. Height-2 CoW tree (> 337 * 84 = 28,308 refs): 1-entry edit writes <= 3 pages and root collapses cleanly */
	{
		enum { BIG_N = 28500 };
		SiftTierPartRef *big = palloc(BIG_N * sizeof(SiftTierPartRef));
		SiftTierPartRef upd = make_ref(14250, 7, 555555);
		SiftManifestEdit eb = {.set_tier = big, .nset_tier = BIG_N};
		SiftManifestEdit eu = {.set_tier = &upd, .nset_tier = 1};
		uint64	   *drop_most = palloc((BIG_N - 10) * sizeof(uint64));
		SiftManifestEdit ed = {.drop_tier_gens = drop_most, .ndrop_tier = BIG_N - 10};

		store_reset();
		meta = (SiftColMetaPageData) {.tier_dir_blk = InvalidBlockNumber, .manifest_version = 1};
		for (int i = 0; i < BIG_N; i++)
			big[i] = make_ref((uint64) i + 1, 1, 2048 + (uint64) i);
		apply_tier_commit(&meta, &eb, NULL, 0, &ncreated, &nold, &npages);
		SIFT_CHECK(meta.ntier_parts == BIG_N);

		page_reads = 0;
		page_writes = 0;
		apply_tier_commit(&meta, &eu, NULL, 0, &ncreated, &nold, &npages);
		SIFT_CHECKF(ncreated == 3 && nold == 3 && page_writes == 3 && page_reads == 3,
					"height-2 1-entry edit expected 3/3/3/3 pages, got created=%d old=%d writes=%d reads=%d",
					ncreated, nold, page_writes, page_reads);

		/* Drop all but 10 entries: root collapses from level 2 to single level-0 leaf with fresh gen */
		for (int i = 0; i < BIG_N - 10; i++)
			drop_most[i] = (uint64) (i + 11);
		apply_tier_commit(&meta, &ed, NULL, 0, &ncreated, &nold, &npages);
		SIFT_CHECK(meta.ntier_parts == 10);
		read_back = sift_manifest_read_tier(NULL, &meta, &nread);
		SIFT_CHECK(nread == 10 && read_back[0].part_gen == 1 && read_back[9].part_gen == 10);
		pfree(read_back);
		blks_after = sift_manifest_tier_blocks(NULL, &meta, &nblocks);
		SIFT_CHECKF(nblocks == 1, "collapsed 10-ref tree must be 1 leaf page (got %d)", nblocks);
		pfree(blks_after);
		pfree(drop_most);
		pfree(big);
	}

	pfree(init_refs);
}

static void
test_tierdir_cow_and_batch(void)
{
	SIFT_CHECKF(pgshim_try(run_tierdir_cow, NULL), "tierdir CoW test failed: %s", pgshim_errmsg);

	/* Verify dynamic SIFT_TIER_BATCH scaling */
#ifdef SIFT_TIER_BATCH_MAX
	SIFT_CHECK(SIFT_TIER_BATCH_MIN == 8);
	SIFT_CHECK(SIFT_TIER_BATCH_MAX >= 64);
	SIFT_CHECK(sift_tier_batch_size(0) == SIFT_TIER_BATCH_MIN);
	SIFT_CHECK(sift_tier_batch_size(8) == SIFT_TIER_BATCH_MIN);
	SIFT_CHECK(sift_tier_batch_size(64) > SIFT_TIER_BATCH_MIN);
	SIFT_CHECK(sift_tier_batch_size(128) > sift_tier_batch_size(64));
	SIFT_CHECK(sift_tier_batch_size(100000) == SIFT_TIER_BATCH_MAX);
	SIFT_CHECK(sift_tier_batch_size(17) == SIFT_TIER_BATCH_MIN && sift_tier_batch_size(195) == 97 && sift_tier_batch_size(513) == SIFT_TIER_BATCH_MAX);
#else
	SIFT_CHECKF(false, "SIFT_TIER_BATCH must scale dynamically (missing SIFT_TIER_BATCH_MAX / sift_tier_batch_size)");
#endif
}

/* ---- T3-17a: Sorted FSM slab dir + O(1) lowest_with_free + reclaim ---- */

static void
init_chain_page(BlockNumber blk, BlockNumber next_chain, BlockNumber host_nblocks)
{
	Page		pg = (Page) store_page(blk);
	SiftFsmChainPageData *cp;

	sift_page_init_part(pg, SIFT_PT_FSM_SLABS, 0, 0);
	cp = CHAINP(pg);
	cp->magic = SIFT_FSM_CHAIN_MAGIC;
	cp->slabs.nslabs = 1;
	cp->slabs.chain = next_chain;
	sift_fsm_slab_init(&cp->slabs.slab[0], blk, host_nblocks);
	cp->slabs.slab[0].free[0] &= ~UINT64CONST(1);	/* host page itself is in use */
	sift_fsm_slab_page_seal(pg);
}

static void
run_fsm_slab_dir(void *arg)
{
	/*
	 * Build an allocator root + 10 chain pages (~1,800 slabs) whose slab start
	 * addresses are deliberately interleaved / out-of-order across pages:
	 * root holds high addresses, chain pages hold lower and interleaved addresses.
	 */
	enum { NCHAIN = 10, PER_PAGE = 160 };
	Page		root = (Page) store_page(SIFT_FSM_BLKNO);
	SiftFsmMetaPageData *m;
	SiftFsmSlabTable *rt;
	BlockNumber chain_blks[NCHAIN];
	SiftFsmSlabDir d;
	uint32		total_free = 0;

	(void) arg;
	store_reset();

	/* Initialize root with first slab [2, 10) */
	sift_page_init_part(root, SIFT_PT_FSM_META, 0, 0);
	m = FSMM(root);
	m->magic = SIFT_FSM_MAGIC;
	m->version = SIFT_FSM_VERSION;
	rt = SLABS(root);
	rt->nslabs = 1;
	sift_fsm_slab_init(&rt->slab[0], 2, 8);
	rt->slab[0].free[0] &= ~UINT64CONST(1);	/* blk 2 in use */
	total_free += 7;

	/* Put high-address slabs in root (stride 1024 starting at 500000) */
	for (int i = 0; i < 120; i++)
	{
		BlockNumber start = 500000 + (BlockNumber) i * 1024;

		sift_fsm_slab_insert(rt, start, 64);
		total_free += 64;
	}

	/* Chain pages with interleaved lower/middle/higher addresses */
	for (int p = 0; p < NCHAIN; p++)
		chain_blks[p] = 100 + (BlockNumber) (NCHAIN - 1 - p) * 200;

	rt->chain = chain_blks[0];
	for (int p = 0; p < NCHAIN; p++)
	{
		BlockNumber next = (p + 1 < NCHAIN) ? chain_blks[p + 1] : 0;
		SiftFsmSlabTable *ct;

		init_chain_page(chain_blks[p], next, 64);
		total_free += 63;
		ct = &CHAINP(store_page(chain_blks[p]))->slabs;
		for (int j = 0; j < PER_PAGE; j++)
		{
			/* Interleave across chain pages so page order != address order */
			BlockNumber start = 10000 + (BlockNumber) (j * NCHAIN + (NCHAIN - 1 - p)) * 128;

			sift_fsm_slab_insert(ct, start, 64);
			total_free += 64;
		}
		sift_fsm_slab_page_seal(store_page(chain_blks[p]));
	}
	m->meta_free_count = total_free;

	d = sift_fsm_dir_read(NULL, root, NULL);
	SIFT_CHECK(d.n == 1 + 120 + NCHAIN * (1 + PER_PAGE));

	/* 1. Verify slabs in SiftFsmSlabDir are strictly sorted by base (start) */
	for (uint32 k = 1; k < d.n; k++)
	{
		SIFT_CHECKF(d.slab[k - 1]->start + d.slab[k - 1]->nblocks <= d.slab[k]->start,
					"slab dir not sorted by base at k=%u: [%u,+%u) vs %u",
					k, d.slab[k - 1]->start, d.slab[k - 1]->nblocks, d.slab[k]->start);
	}

	/* 2. Verify O(log S) binary search sift_fsm_dir_find across every slab and gap */
	for (uint32 k = 0; k < d.n; k++)
	{
		BlockNumber st = d.slab[k]->start;
		uint32		nb = d.slab[k]->nblocks;

		SIFT_CHECK(sift_fsm_dir_find(&d, st) == (int) k);
		SIFT_CHECK(sift_fsm_dir_find(&d, st + nb / 2) == (int) k);
		SIFT_CHECK(sift_fsm_dir_find(&d, st + nb - 1) == (int) k);
		SIFT_CHECK(sift_fsm_dir_find(&d, st + nb) == -1);
	}
	SIFT_CHECK(sift_fsm_dir_find(&d, 0) == -1);
	SIFT_CHECK(sift_fsm_dir_find(&d, 1) == -1);
	SIFT_CHECK(sift_fsm_dir_find(&d, 9999999) == -1);

	/* 3. Verify O(1) lowest_with_free index exists and tracks transitions accurately */
#ifdef SIFT_FSM_DIR_INDEXED
	SIFT_CHECK(d.lowest_free == 0);
	SIFT_CHECK(lowest_with_free(&d) == 0);
#else
	SIFT_CHECKF(false, "SiftFsmSlabDir must maintain O(1) lowest_with_free bitmap/min-index");
#endif

	/*
	 * 4. Exhaust the lowest 3 slabs block-by-block via sift_fsm_dir_take and verify
	 *    monotonic lowest-block allocation order, then free a block in slab 0 and verify
	 *    lowest_with_free immediately drops back to slab 0.
	 */
	{
		BlockNumber prev = 0;
		BlockNumber first_taken = InvalidBlockNumber;
		int			take_cnt = 7 + 63 + 63;	/* slab 0 (7 free) + 2 chain host slabs (63 free each) */

		for (int i = 0; i < take_cnt; i++)
		{
			BlockNumber b = sift_fsm_dir_take(&d);

			SIFT_CHECK(b != InvalidBlockNumber);
			SIFT_CHECKF(b > prev, "sift_fsm_dir_take must return ascending lowest free block (%u <= %u)", b, prev);
			if (i == 0)
				first_taken = b;
			prev = b;
		}
		SIFT_CHECK(first_taken == 3);
		SIFT_CHECK(lowest_with_free(&d) == 3);

		/* Free a single block in slab 0: lowest_with_free must jump back to 0 in O(1) */
		sift_fsm_dir_put(&d, 5);
		SIFT_CHECK(lowest_with_free(&d) == 0);
		SIFT_CHECK(sift_fsm_dir_take(&d) == 5);
		SIFT_CHECK(lowest_with_free(&d) == 3);

		/* Free a block in slab 1, claim it back, verify lowest_with_free advances again */
		sift_fsm_dir_put(&d, d.slab[1]->start + 10);
		SIFT_CHECK(lowest_with_free(&d) == 1);
		sift_fsm_dir_claim(&d, d.slab[1]->start + 10);
		SIFT_CHECK(lowest_with_free(&d) == 3);
	}

	/* 5. Verify plan_empty_dir picks highest-address empty chain slab first, never slab 0..1; truncating takes only the slab at the file tail */
	{
		EmptyVictim v;
		const SiftFsmSlab *top = d.slab[d.n - 1];
		int			idx;

		SIFT_CHECK(plan_empty_dir(&d, 9999999, false, &v, 1) == 1);
		idx = sift_fsm_dir_find(&d, v.start);
		SIFT_CHECK(idx >= SIFT_FSM_KEEP_SLABS);
		SIFT_CHECK(d.on[idx] > 0);
		SIFT_CHECK(sift_fsm_slab_all_free(d.slab[idx]));
		SIFT_CHECK(plan_empty_dir(&d, 9999999, true, &v, 1) == 0);
		SIFT_CHECK(plan_empty_dir(&d, top->start + top->nblocks, true, &v, 1) == 1);
		SIFT_CHECK(v.start == top->start);
	}

	/* 5b. Verify occupancy-aware sift_fsm_dir_take prefers partially occupied slab over wholly empty recyclable slab */
	{
		int			empty_k = lowest_with_free(&d);
		int			part_k = empty_k + 1;
		uint32		before_used = sift_fsm_slab_used(d.slab[empty_k]);
		BlockNumber claimed_blk = d.slab[part_k]->start + 1;
		BlockNumber picked;

		sift_fsm_dir_claim(&d, claimed_blk);
		picked = sift_fsm_dir_take(&d);
		SIFT_CHECK(sift_fsm_dir_find(&d, picked) == part_k);
		SIFT_CHECK(sift_fsm_slab_used(d.slab[empty_k]) == before_used);
		sift_fsm_dir_put(&d, picked);
		sift_fsm_dir_put(&d, claimed_blk);
	}

	/* 6. Exhaust ALL remaining free blocks and confirm lowest_with_free == -1 */
	{
		uint32		rem = m->meta_free_count;

		for (uint32 i = 0; i < rem; i++)
			SIFT_CHECK(sift_fsm_dir_take(&d) != InvalidBlockNumber);
		SIFT_CHECK(m->meta_free_count == 0);
		SIFT_CHECK(lowest_with_free(&d) == -1);
		SIFT_CHECK(sift_fsm_dir_take(&d) == InvalidBlockNumber);
	}

	/* 7. Verify writable() chain-page WAL registration preserves sorted index & O(1) lowest_free */
	{
		SiftXlog	x = {0};
		SiftFsmSlabDir dx;
		BlockNumber target_blk = d.slab[1]->start + 5;
		int			chain_p;

		sift_fsm_dir_free(&d);
		dx = sift_fsm_dir_read(NULL, root, &x);
		chain_p = dx.on[1];
		SIFT_CHECK(chain_p > 0 && dx.own[chain_p]);
		SIFT_CHECK(dx.lowest_free == 1);	/* slab 0 in root was exhausted in step 6 */
		sift_fsm_dir_claim(&dx, target_blk);
		SIFT_CHECK(!dx.own[chain_p] && x.n == 1);
		SIFT_CHECK(sift_fsm_dir_find(&dx, target_blk) == 1);
		SIFT_CHECK(dx.lowest_free == 1);
		sift_fsm_dir_put(&dx, target_blk);
		SIFT_CHECK(dx.lowest_free == 1);
		sift_fsm_dir_free(&dx);
		return;
	}
}

static void
test_fsm_slab_dir(void)
{
	SIFT_CHECKF(pgshim_try(run_fsm_slab_dir, NULL), "FSM slab dir test failed: %s", pgshim_errmsg);
}

int
main(void)
{
	test_tierdir_cow_and_batch();
	test_fsm_slab_dir();
	free(BufferBlocks);
	return sift_check_summary();
}
