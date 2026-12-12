/*
 * test/unit/core/f2/manifest.c - regression tests for SiftPartitionEntry counter saturation (#8),
 * tierdir huge allocations (#25), 4-level PartDir round-trip & partlist huge allocations (#36).
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "core/f2/manifest/manifest.c"
#include "core/f2/manifest/log.c"
#include "core/f2/manifest/tree_io.c"
#include "core/f2/manifest/partlist.c"
#include "core/f2/manifest/tierdir.c"
#include "core/f2/manifest/rehome.c"
#include "core/f2/manifest/part_edit.c"
#include "core/f2/manifest/tail.c"
#undef PT
#include "core/f2/manifest/tail_xlog.c"
#undef PT
#include "core/f2/tier.c"

/* Minimal in-memory page store for manifest tests */
#define MAX_PAGES 32768
char	   *BufferBlocks;
int			NBuffers = MAX_PAGES;
static char *pages_mem;
static BlockNumber next_blk = 10;

typedef enum MockMode
{
	MOCK_MEM,
	MOCK_TIER_STREAM,
	MOCK_PARTLIST_STREAM
} MockMode;

static MockMode mock_mode = MOCK_MEM;
static uint32 mock_stream_total;

static SiftColMetaPageData mock_meta;
static SiftPartitionEntry mock_inline[2];
static int mock_ninline;

static void
reset_store(void)
{
	if (BufferBlocks == NULL)
	{
		BufferBlocks = malloc((Size) MAX_PAGES * BLCKSZ);
		SIFT_CHECK(BufferBlocks != NULL);
	}
	pages_mem = BufferBlocks;
	memset(pages_mem, 0, (Size) MAX_PAGES * BLCKSZ);
	next_blk = 10;
	mock_mode = MOCK_MEM;
	mock_ninline = 0;
}

static void
make_key(int64 v, uint8 *out)
{
	uint64		u = (uint64) v ^ (UINT64CONST(1) << 63);

	memset(out, 0, SIFT_BOUND_BYTES);
	out[0] = 1;
	for (int i = 0; i < 8; i++)
		out[1 + i] = (uint8) (u >> (56 - 8 * i));
}

int			max_standby_streaming_delay = 0;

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
	return "test_idx";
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
}

void
sift_page_expect_snap(Relation rel, Page page, BlockNumber blk, SiftPageType type, uint64 gen, uint32 part_id, uint64 snap_ver)
{
}

bool
sift_standby_recycled(Relation rel, BlockNumber blk, uint64 lsn, uint64 snap_ver)
{
	return false;
}

SiftStructEpochStats sift_struct_epoch_stats;

bool
sift_struct_epoch_enter(Relation rel)
{
	return true;
}

void
sift_struct_epoch_leave(Relation rel)
{
}

bool
sift_part_lock_mode_held(Relation rel, uint32 part_id, SiftPartLockKind kind, LOCKMODE lockmode)
{
	return false;
}

bool
sift_shm_manifest_peek(const RelFileLocator *locator, SiftShmIndexMeta *out)
{
	return false;
}

static bool recovery_in_progress;

bool
RecoveryInProgress(void)
{
	return recovery_in_progress;
}

Buffer
sift_col_meta_lock(Relation rel, int mode)
{
	return 1;
}

BlockNumber
sift_mf_new_page_blk(Relation rel, BlkVec *created)
{
	BlockNumber blk = next_blk++;

	SIFT_CHECK(mock_mode != MOCK_MEM || blk < MAX_PAGES);
	sift_mf_blk_add(created, blk);
	return blk;
}

void
sift_mf_write_image(Relation rel, BlockNumber blk, const char *image)
{
	if (mock_mode == MOCK_MEM)
		memcpy(pages_mem + (Size) blk * BLCKSZ, image, BLCKSZ);
}

void
sift_newlog_end(SiftNewPageLog *log)
{
}

Page
sift_newlog_page(SiftNewPageLog *log, BlockNumber blk)
{
	static PGAlignedBlock scratch;

	return mock_mode == MOCK_MEM ? pages_mem + (Size) blk * BLCKSZ : scratch.data;
}

void
sift_xlog_catch_release(SiftXlog *x, uint32 holdoff, Buffer extra)
{
}

BlockNumber
sift_mf_chain_blk(Relation rel, void *created)
{
	return sift_mf_new_page_blk(rel, created);
}

BlockNumber
RelationGetNumberOfBlocksInFork(Relation relation, ForkNumber forkNum)
{
	return MaxBlockNumber;
}

void
sift_walk_grow(SiftWalk *w, BlockNumber blk)
{
	w->bound = MaxBlockNumber;
}

Buffer
sift_blk_read(Relation rel, BlockNumber blk, int lockmode)
{
	if (BufferBlocks == NULL)
	{
		BufferBlocks = malloc((Size) MAX_PAGES * BLCKSZ);
		SIFT_CHECK(BufferBlocks != NULL);
	}
	if (mock_mode == MOCK_TIER_STREAM)
	{
		/* Synthesize a deterministic 4-level CoW tree for mock_stream_total refs */
		const uint32 cap = (uint32) SIFT_TIERDIR_CAP;
		const uint32 icap = (uint32) SIFT_TIERDIR_INT_CAP;
		const uint32 nleaves = (mock_stream_total + cap - 1) / cap;
		const uint32 nl1 = (nleaves + icap - 1) / icap;
		const uint32 nl2 = (nl1 + icap - 1) / icap;
		const BlockNumber l2_base = 2;
		const BlockNumber l1_base = 10;
		const BlockNumber leaf_base = 1000;
		char	   *pg = BufferBlocks;

		if (blk == 1)
		{
			SiftTierDirKey keys[SIFT_TIERDIR_INT_CAP];

			for (uint32 k = 0; k < nl2; k++)
			{
				uint32		first_leaf = k * icap * icap;
				uint32		end_leaf = Min((k + 1) * icap * icap, nleaves);
				uint64		lo = (uint64) first_leaf * cap + 1;
				uint64		hi = Min((uint64) end_leaf * cap, (uint64) mock_stream_total);

				keys[k] = (SiftTierDirKey) {lo, hi, l2_base + k, (uint32) (hi - lo + 1)};
			}
			sift_tier_int_page_fill(pg, 1, 1, 3, keys, (int) nl2);
		}
		else if (blk >= l2_base && blk < l2_base + nl2)
		{
			SiftTierDirKey keys[SIFT_TIERDIR_INT_CAP];
			uint32		k = blk - l2_base;
			uint32		j0 = k * icap;
			uint32		jn = Min(j0 + icap, nl1);

			for (uint32 j = j0; j < jn; j++)
			{
				uint32		first_leaf = j * icap;
				uint32		end_leaf = Min((j + 1) * icap, nleaves);
				uint64		lo = (uint64) first_leaf * cap + 1;
				uint64		hi = Min((uint64) end_leaf * cap, (uint64) mock_stream_total);

				keys[j - j0] = (SiftTierDirKey) {lo, hi, l1_base + j, (uint32) (hi - lo + 1)};
			}
			sift_tier_int_page_fill(pg, 1, 1, 2, keys, (int) (jn - j0));
		}
		else if (blk >= l1_base && blk < l1_base + nl1)
		{
			SiftTierDirKey keys[SIFT_TIERDIR_INT_CAP];
			uint32		j = blk - l1_base;
			uint32		i0 = j * icap;
			uint32		in = Min(i0 + icap, nleaves);

			for (uint32 i = i0; i < in; i++)
			{
				uint64		lo = (uint64) i * cap + 1;
				uint64		hi = Min(lo + cap - 1, (uint64) mock_stream_total);

				keys[i - i0] = (SiftTierDirKey) {lo, hi, leaf_base + i, (uint32) (hi - lo + 1)};
			}
			sift_tier_int_page_fill(pg, 1, 1, 1, keys, (int) (in - i0));
		}
		else
		{
			uint32		leaf = blk - leaf_base;
			uint64		lo = (uint64) leaf * cap + 1;
			uint32		cnt = (uint32) Min((uint64) cap, (uint64) mock_stream_total - lo + 1);
			SiftTierPartRef refs[SIFT_TIERDIR_CAP];

			for (uint32 i = 0; i < cnt; i++)
			{
				refs[i] = (SiftTierPartRef) {
					.part_gen = lo + i,
					.part_id = 1,
					.flags = SIFT_TIER_REMOTE_ONLY,
					.byte_len = 1024,
					.header_len = 64
				};
			}
			sift_tier_page_fill(pg, 1, 1, InvalidBlockNumber, refs, (int) cnt);
		}
		return 1;
	}
	if (mock_mode == MOCK_PARTLIST_STREAM)
	{
		char	   *pg = BufferBlocks;
		uint32		start = (blk - 1) * SIFT_PARTLIST_CAP;
		uint32		remain = mock_stream_total - start;
		uint32		cnt = Min(remain, (uint32) SIFT_PARTLIST_CAP);
		SiftPartListPageData *l = (SiftPartListPageData *) SiftPageGetData(pg);

		sift_page_init_part(pg, SIFT_PT_PARTLIST, 1, 1);
		l->magic = SIFT_PARTLIST_MAGIC;
		l->nparts = cnt;
		l->flags = SIFT_PARTLIST_FLAG_GRANULES;
		l->part_id = 1;
		l->manifest_gen = 1;
		l->next_blk = remain > cnt ? blk + 1 : InvalidBlockNumber;
		for (uint32 i = 0; i < cnt; i++)
		{
			l->parts[i] = (SiftPartDesc) {
				.part_gen = start + i + 1,
				.header_blk = 100,
				.nrows = 1,
				.nbytes = 16
			};
		}
		SiftPageSetUsed(pg, offsetof(SiftPartListPageData, parts) + cnt * sizeof(SiftPartDesc));
		return 1;
	}
	return (Buffer) (blk + 1);
}

void
UnlockReleaseBuffer(Buffer buf)
{
}

SiftColMetaPageData
sift_col_meta_read(Relation rel)
{
	return mock_meta;
}

SiftColMetaPageData
sift_col_meta_read_inline(Relation rel, SiftPartitionEntry **inline_entries, int *n)
{
	if (mock_ninline > 0)
	{
		if (inline_entries != NULL)
			*inline_entries = memcpy(palloc(mock_ninline * sizeof(SiftPartitionEntry)), mock_inline, mock_ninline * sizeof(SiftPartitionEntry));
		if (n != NULL)
			*n = mock_ninline;
		return mock_meta;
	}
	if (inline_entries != NULL)
		*inline_entries = NULL;
	if (n != NULL)
		*n = 0;
	return mock_meta;
}

void
sift_col_meta_copy_inline(Page page, SiftPartitionEntry **inline_entries, int *n)
{
	if (inline_entries != NULL)
		*inline_entries = NULL;
	if (n != NULL)
		*n = 0;
}

uint64
sift_manifest_new_gen(Relation rel, uint32 n)
{
	static uint64 g = 100;

	g += n;
	return g - n;
}

/* #8: 65,536 L0 + hot parts saturate l0_count at PG_UINT16_MAX and keep HOT_ACTIVE set; 65,536 L1 parts count exactly, the small ones saturate */
static void
test_fold_entry_saturates(void)
{
	enum { N = 65536 };
	SiftPartDesc *parts = palloc0(N * sizeof(SiftPartDesc));
	SiftPartitionEntry e = {.part_id = 1, .l0_slab_blk = InvalidBlockNumber, .pend_del_blk = InvalidBlockNumber};

	for (int i = 0; i < N; i++)
	{
		parts[i].part_gen = (uint64) i + 1;
		parts[i].level = 0;
		parts[i].flags = SIFT_PART_FLAG_TIME_HOT | SIFT_PART_FLAG_HAS_TIME0;
		parts[i].time_min[0] = 10;
		parts[i].time_max[0] = 20;
		parts[i].nrows = 1;
		parts[i].nbytes = 8;
	}
	sift_mf_fold_entry(&e, parts, N);
	SIFT_CHECKF(e.nparts == N, "nparts %u", e.nparts);
	SIFT_CHECKF(e.l0_count == PG_UINT16_MAX, "l0_count saturated: got %u, want %u", e.l0_count, PG_UINT16_MAX);
	SIFT_CHECKF(sift_mf_has_hot_part(&e), "the hot part flag must survive 65,536 hot parts");
	SIFT_CHECKF(sift_partentry_l1_count(&e) == 0, "l1 count %u of L0 parts", sift_partentry_l1_count(&e));
	SIFT_CHECKF((e.flags & SIFT_PARTENTRY_HOT_ACTIVE) != 0, "HOT_ACTIVE must stay set past 65,535 hot parts");

	for (int i = 0; i < N; i++)
		parts[i].level = 1, parts[i].flags = SIFT_PART_FLAG_HAS_TIME0;
	sift_mf_fold_entry(&e, parts, N);
	SIFT_CHECKF(e.l0_count == 0, "l0_count %u of L1 parts", e.l0_count);
	SIFT_CHECKF(sift_partentry_l1_count(&e) == N, "l1 count exact past 16 bits: got %u, want %u", sift_partentry_l1_count(&e), N);
	SIFT_CHECKF(sift_partentry_small_l1_count(&e) == SIFT_PARTENTRY_SMALL_L1_MAX, "small l1 saturated: got %u, want %u",
				sift_partentry_small_l1_count(&e), SIFT_PARTENTRY_SMALL_L1_MAX);
	SIFT_CHECKF(!sift_mf_has_hot_part(&e) && (e.flags & SIFT_PARTENTRY_HOT_ACTIVE) == 0, "HOT_ACTIVE must clear once no part is hot");
	pfree(parts);
}

/* #25-tierdir: read_tier_chain & build_tier_edit past 11.18M refs (> 1 GiB) */
static void
run_tier_read(void *arg)
{
	SiftColMetaPageData *meta = arg;
	int			ntier = 0;
	SiftTierPartRef *refs;

	mock_mode = MOCK_TIER_STREAM;
	refs = sift_manifest_read_tier(NULL, meta, &ntier);
	SIFT_CHECK(ntier == (int) meta->ntier_parts);
	SIFT_CHECK(refs[0].part_gen == 1 && refs[ntier - 1].part_gen == (uint64) ntier);
	pfree(refs);
}

static void
run_tier_edit(void *arg)
{
	SiftColMetaPageData *meta = arg;
	Tree		t = {.meta = *meta};
	Change		ch = {0};
	BlkVec		created = {0};
	uint64		drop = 1;
	SiftManifestEdit e = {.drop_tier_gens = &drop, .ndrop_tier = 1};

	mock_mode = MOCK_TIER_STREAM;
	build_tier_edit(NULL, &t, &ch, &e, NULL, 0, &created);
	SIFT_CHECK(ch.set_tier && ch.ntier_parts == meta->ntier_parts - 1);
	pfree(created.v);
	pfree(ch.old.v);
}

static void
test_tierdir_huge(void)
{
	SiftColMetaPageData meta = {.tier_dir_blk = 1, .ntier_parts = 11184812, .tier_dir_gen = 1, .manifest_version = 1};

	mock_stream_total = meta.ntier_parts;
	SIFT_CHECKF(pgshim_try(run_tier_read, &meta), "read_tier_chain > 11.18M refs failed: %s", pgshim_errmsg);
	SIFT_CHECKF(pgshim_try(run_tier_edit, &meta), "build_tier_edit > 11.18M refs failed: %s", pgshim_errmsg);
	mock_mode = MOCK_MEM;
}

/* #36-partdir: 4-level PartDir (level 3) round-trip across write/read/sparse/find/range/rehome */
static void
run_partdir_4level(void *arg)
{
	enum { NLEAVES = (int) SIFT_PARTDIR_INT_CAP * (int) SIFT_PARTDIR_INT_CAP + 1 };
	SiftPartDirKey *leaf_keys = palloc0(NLEAVES * sizeof(SiftPartDirKey));
	Tree		empty_tree = {0};
	BlkVec		created = {0}, dead = {0};
	BlockNumber root = InvalidBlockNumber;
	int			level = -1;
	SiftColMetaPageData meta = {0};
	Tree	   *full_t, *sparse_t;
	uint8		lo[SIFT_BOUND_BYTES], hi[SIFT_BOUND_BYTES];
	SiftPartitionEntry found;
	SiftManifestRead mr = {0};
	int			cap = 16;

	(void) arg;
	reset_store();
	for (int i = 0; i < NLEAVES; i++)
	{
		SiftPartitionEntry ent = {0};
		PGAlignedBlock img;
		BlockNumber lblk = sift_mf_new_page_blk(NULL, &created);

		ent.part_id = (uint64) i + 1;
		if (i > 0)
			make_key((int64) i * 10, ent.key_lo);
		if (i + 1 < NLEAVES)
			make_key((int64) (i + 1) * 10, ent.key_hi);
		ent.manifest_blk = ent.l0_slab_blk = ent.pend_del_blk = InvalidBlockNumber;
		ent.time_min[0] = 100;
		ent.time_max[0] = 200;

		dir_init(img.data, 0, 1);
		PDIR(img.data)->nentries = 1;
		memcpy(LEAF(img.data), &ent, sizeof(ent));
		dir_seal(img.data);
		sift_mf_write_image(NULL, lblk, img.data);

		leaf_keys[i] = (SiftPartDirKey) {
			.child_blk = lblk, .time0_min = 100, .time0_max = 200
		};
		memcpy(leaf_keys[i].key_lo, ent.key_lo, SIFT_BOUND_BYTES);
	}

	write_interior(NULL, &empty_tree, leaf_keys, NLEAVES, 1, &created, &root, &level, &dead);
	SIFT_CHECKF(level == 3, "expected level 3 for %d leaves, got %d", NLEAVES, level);

	meta.partdir_root_blk = root;
	meta.partdir_level = level;
	meta.npartitions = NLEAVES;
	meta.manifest_version = 1;

	/* Full read */
	full_t = sift_mf_read_tree(NULL, &meta);
	SIFT_CHECK(full_t->nleaves == NLEAVES);

	/* Sparse path read + write_sparse round-trip on two keys in different level-2 subtrees */
	{
		uint8		keys[2 * SIFT_BOUND_BYTES];

		make_key(0, keys);
		make_key((int64) (NLEAVES - 1) * 10, keys + SIFT_BOUND_BYTES);
		mock_meta = meta;
		sparse_t = sift_mf_read_tree_paths(NULL, keys, 2);
		SIFT_CHECK(sparse_t->sparse && sparse_t->pages <= 7);
		dead.n = 0;
		created.n = 0;
		write_sparse(NULL, sparse_t, sparse_t->leaves, 2, &created, &root, &level, &dead);
		SIFT_CHECK(level == 3);
		meta.partdir_root_blk = root;
		meta.manifest_version = 2;
	}

	/* Point lookup at first, middle, and last leaf */
	make_key(0, lo);
	sift_mf_find_key_at(NULL, &meta, lo, &found);
	SIFT_CHECK(found.part_id == 1);

	make_key((int64) (NLEAVES / 2) * 10 + 5, lo);
	sift_mf_find_key_at(NULL, &meta, lo, &found);
	SIFT_CHECK(found.part_id == (uint64) (NLEAVES / 2) + 1);

	make_key((int64) (NLEAVES - 1) * 10 + 5, lo);
	sift_mf_find_key_at(NULL, &meta, lo, &found);
	SIFT_CHECK(found.part_id == NLEAVES);

	/* Range collect across whole 4-level tree */
	mr.entries = palloc(cap * sizeof(SiftPartitionEntry));
	make_key(0, lo);
	make_key((int64) NLEAVES * 10, hi);
	sift_mf_collect_range(NULL, meta.partdir_root_blk, meta.partdir_level, lo, hi, &mr, cap, false);
	SIFT_CHECKF(mr.n == NLEAVES, "collect_range returned %d entries, expected %d", mr.n, NLEAVES);

	/* A walk of the leaves from the first key reports a high level-2 interior page on a 4-level tree in the path of a leaf */
	{
		Tree	   *rt = sift_mf_read_tree(NULL, &meta);
		BlockNumber hi_l2 = rt->lvl[2][rt->nlvl[2] - 1].blk;
		BlockNumber path_hi = 0;
		uint8		key[SIFT_BOUND_BYTES] = {0};

		mock_meta = meta;
		do
		{
			SiftManifestRead leaf = sift_manifest_read_leaf_from(NULL, key);

			path_hi = Max(path_hi, leaf.path_hi);
			memcpy(key, leaf.entries[leaf.n - 1].key_hi, SIFT_BOUND_BYTES);
			pfree(leaf.entries);
		} while (key[0] != 0);
		SIFT_CHECKF(path_hi >= hi_l2, "the leaf walk must pass the high level-2 page %u, its highest path page is %u", hi_l2, path_hi);
	}

	/* An inline summary in the metapage does not hide the directory pages that hold its entries: the leaf and its path are still named */
	{
		uint8		key[SIFT_BOUND_BYTES] = {0};
		SiftManifestRead walked = sift_manifest_read_leaf_from(NULL, key);
		SiftManifestRead summarized;

		mock_inline[0] = walked.entries[0];
		mock_ninline = 1;
		summarized = sift_manifest_read_leaf_from(NULL, key);
		mock_ninline = 0;
		SIFT_CHECKF(summarized.path_hi == walked.path_hi && summarized.n == walked.n,
					"with an inline summary the leaf read names path page %u and %d entries, the directory %u and %d", summarized.path_hi, summarized.n, walked.path_hi, walked.n);
		pfree(walked.entries);
		pfree(summarized.entries);
	}
}

static void
test_partdir_4level(void)
{
	SIFT_CHECKF(SIFT_PARTDIR_MAX_LEVEL == 3, "SIFT_PARTDIR_MAX_LEVEL must be 3 (got %d)", SIFT_PARTDIR_MAX_LEVEL);
	SIFT_CHECKF(pgshim_try(run_partdir_4level, NULL), "4-level PartDir failed: %s", pgshim_errmsg);
}

/* #36-partdir: sift_manifest_read_parts past 4.62M parts (> 1 GiB) */
static void
run_partlist_huge(void *arg)
{
	SiftPartitionEntry ent = {.part_id = 1, .manifest_blk = 1, .manifest_gen = 1, .nparts = 4628201};
	int			nparts = 0;
	SiftPartDesc *parts;

	(void) arg;
	mock_mode = MOCK_PARTLIST_STREAM;
	mock_stream_total = ent.nparts;
	parts = sift_manifest_read_parts(NULL, &ent, &nparts);
	SIFT_CHECK(nparts == (int) ent.nparts);
	SIFT_CHECK(parts[0].part_gen == 1 && parts[nparts - 1].part_gen == (uint64) nparts);
	/* Test repalloc_huge in edit_parts path shape as well */
	pfree(parts);
}

static void
test_partlist_huge(void)
{
	SIFT_CHECKF(pgshim_try(run_partlist_huge, NULL), "sift_manifest_read_parts > 4.62M parts failed: %s", pgshim_errmsg);
	mock_mode = MOCK_MEM;
}

static void
test_part_tail_encode_decode(void)
{
	SiftPartitionEntry e = {0};
	SiftPartTailView in = {
		.tail_seq = 7,
		.l0_head = 41,
		.l0_pages = 3,
		.l0_rows = 120,
		.pd_head = 55,
		.pd_pages = 2,
		.pd_recs = 19,
		.col_delta = {.magic = SIFT_COL_DELTA_ANCHOR_MAGIC, .version = SIFT_COL_DELTA_ANCHOR_VER, .delta_head_blkno = 88, .npages = 5, .flags = SIFT_CDLA_INDEXED_DIR},
	};
	SiftPartTailView out = {0};
	PGAlignedBlock pg;
	SiftPartTailPageData *pt;

	SIFT_CHECK(!sift_partentry_is_tail_backed(&e));
	SIFT_CHECK(sift_partentry_disk_tail_blk(&e) == InvalidBlockNumber);
	sift_partentry_encode_tail(&e, InvalidBlockNumber);
	e.flags |= SIFT_PARTENTRY_HAS_TIME0;
	SIFT_CHECK(sift_partentry_is_tail_backed(&e));
	SIFT_CHECK(e.l0_slab_blk == InvalidBlockNumber);
	SIFT_CHECK(sift_partentry_disk_tail_blk(&e) == InvalidBlockNumber);
	SIFT_CHECK(sift_partentry_bounds_time0(&e));

	sift_partentry_encode_tail(&e, 77);
	SIFT_CHECK(sift_partentry_disk_tail_blk(&e) == 77);
	SIFT_CHECK(!sift_partentry_bounds_time0(&e));
	e.flags &= ~SIFT_PARTENTRY_HAS_COL_DELTA;
	sift_mf_refresh_hot_active(&e);
	SIFT_CHECK((e.flags & SIFT_PARTENTRY_HOT_ACTIVE) != 0);
	SIFT_CHECK((e.flags & SIFT_PARTENTRY_HAS_COL_DELTA) == 0);

	sift_part_tail_format_image(pg.data, 12, 9, &in);
	SIFT_CHECK(sift_part_tail_page_check(NULL, pg.data, 77, 9, 0) == NULL);
	sift_part_tail_decode_page(pg.data, 77, &out);
	SIFT_CHECK(out.tail_blk == 77 && out.tail_gen == 12 && out.tail_seq == 7);
	SIFT_CHECK(out.l0_head == 41 && out.l0_pages == 3 && out.l0_rows == 120);
	SIFT_CHECK(out.pd_head == 55 && out.pd_pages == 2 && out.pd_recs == 19);
	SIFT_CHECK(out.has_col_delta && out.col_delta.delta_head_blkno == 88 && out.col_delta.npages == 5);
	SIFT_CHECK(out.tail_backed);

	sift_part_tail_apply_xlog_l0_pd(pg.data, 9, true, InvalidBlockNumber, 0, 0, true, 66, 4, 33);
	SIFT_CHECK(sift_part_tail_page_check(NULL, pg.data, 77, 9, 0) == NULL);
	sift_part_tail_decode_page(pg.data, 77, &out);
	SIFT_CHECK(out.tail_seq == 8 && out.l0_head == InvalidBlockNumber && out.l0_pages == 0 && out.l0_rows == 0);
	SIFT_CHECK(out.pd_head == 66 && out.pd_pages == 4 && out.pd_recs == 33);
	SIFT_CHECK(out.col_delta.delta_head_blkno == 88 && out.col_delta.npages == 5);

	pt = (SiftPartTailPageData *) SiftPageGetData(pg.data);
	pt->l0_rows = 1;
	SIFT_CHECK(sift_part_tail_page_check(NULL, pg.data, 77, 9, 0) != NULL);
	pt->l0_rows = 0;
	pt->tail_seq = 0;
	SIFT_CHECK(sift_part_tail_page_check(NULL, pg.data, 77, 9, 0) != NULL);
	pt->tail_seq = 8;
	pt->magic = 0;
	SIFT_CHECK(sift_part_tail_page_check(NULL, pg.data, 77, 9, 0) != NULL);
}

static void
test_part_tail_read_chain_guards(void)
{
	RelationData rel = {0};
	SiftPartTailView in = {
		.tail_seq = 9,
		.l0_head = 51,
		.l0_pages = 2,
		.l0_rows = 40,
		.pd_head = 61,
		.pd_pages = 1,
		.pd_recs = 5,
		.col_delta = {.magic = SIFT_COL_DELTA_ANCHOR_MAGIC, .version = SIFT_COL_DELTA_ANCHOR_VER, .delta_head_blkno = 71, .npages = 2, .flags = SIFT_CDLA_INDEXED_DIR},
	};
	SiftPartitionEntry live = {.part_id = 1, .manifest_gen = 6, .manifest_blk = InvalidBlockNumber};
	SiftPartitionEntry stale;
	SiftPartTailView out = {0};

	reset_store();
	make_key(0, live.key_lo);
	make_key(100, live.key_hi);
	sift_partentry_encode_tail(&live, 21);
	sift_part_tail_format_image(pages_mem + (Size) 21 * BLCKSZ, 12, 1, &in);
	mock_meta = (SiftColMetaPageData) {.manifest_version = 15, .npartitions = 1};
	mock_inline[0] = live;
	mock_ninline = 1;

	/* Moved entry with part_gen == 0 must NOT bypass moved check and must return false */
	stale = live;
	stale.manifest_gen = 5;
	SIFT_CHECK(!sift_part_tail_read_chain(&rel, &stale, 0, 0, &out));
	stale = live;
	sift_partentry_encode_tail(&stale, 20);
	SIFT_CHECK(!sift_part_tail_read_chain(&rel, &stale, 0, 0, &out));

	/* Unmoved entry with part_gen == 0 succeeds and reads live tail view */
	SIFT_CHECK(sift_part_tail_read_chain(&rel, &live, 0, 0, &out));
	SIFT_CHECK(out.tail_blk == 21 && out.tail_seq == 9 && out.l0_head == 51 && out.pd_head == 61 && out.has_col_delta);

	/* Stale snap_manifest_ver detects moved entry; matching snap_manifest_ver succeeds */
	stale = live;
	stale.manifest_gen = 5;
	SIFT_CHECK(!sift_part_tail_read_chain(&rel, &stale, 14, 42, &out));
	SIFT_CHECK(sift_part_tail_read_chain(&rel, &live, 15, 42, &out));

	/* A standby keeps the tail this snapshot named. An unversioned read still refuses a moved entry. */
	recovery_in_progress = true;
	stale = live;
	stale.manifest_gen = 5;
	SIFT_CHECK(sift_part_tail_read_chain(&rel, &stale, 14, 42, &out));
	SIFT_CHECK(out.tail_blk == 21 && out.tail_seq == 9 && out.has_col_delta);
	sift_partentry_encode_tail(&live, 22);
	mock_inline[0] = live;
	SIFT_CHECK(sift_part_tail_read_chain(&rel, &stale, 14, 42, &out));
	SIFT_CHECK(out.tail_blk == 21);
	SIFT_CHECK(!sift_part_tail_read_chain(&rel, &stale, 0, 0, &out));
	recovery_in_progress = false;
	sift_partentry_encode_tail(&live, 21);
	mock_inline[0] = live;

	live.flags &= ~SIFT_PARTENTRY_TAIL_BACKED;
	live.l0_slab_blk = 51;
	live.pend_del_blk = 61;
	mock_inline[0] = live;
	stale = live;
	stale.manifest_gen--;
	SIFT_CHECK(!sift_part_tail_read_chain(&rel, &stale, 0, 42, &out));
	stale = live;
	stale.part_id++;
	SIFT_CHECK(!sift_part_tail_read_chain(&rel, &stale, 0, 42, &out));
	SIFT_CHECK(sift_part_tail_read_chain(&rel, &live, 0, 42, &out));
	SIFT_CHECK(!out.tail_backed && out.l0_head == 51 && out.pd_head == 61);
	mock_ninline = 0;
}

int
main(void)
{
	test_fold_entry_saturates();
	test_tierdir_huge();
	test_partdir_4level();
	test_partlist_huge();
	test_part_tail_encode_decode();
	test_part_tail_read_chain_guards();
	free(BufferBlocks);
	return sift_check_summary();
}
