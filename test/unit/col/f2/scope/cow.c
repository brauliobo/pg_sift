#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/scope/ffi.h"

static inline uint32
sift_scope_extent_slot(uint64 off)
{
	return (uint32) ((off & ~SIFT_SCOPE_EXTENT_BIT) >> 32);
}


static inline ScopeHotSubKey
sift_scope_sub_key(const ScopeChunkReader *r, uint64 off, uint64 len, uint32 stream, uint32 sub)
{
	ScopeHotSubKey key = {.locator = r->locator,.chunk_gen = r->part->hdr.part_gen,.stream_id = stream,.sub_idx = sub};

	if ((off & SIFT_SCOPE_EXTENT_BIT) && sift_scope_extent_slot(off) < r->nextents)
	{
		const ScopeChunkExtent *ext = &r->extents[sift_scope_extent_slot(off)];

		key.chunk_gen = ext->chunk_gen;
		key.stream_id = 0;
	}
	else if (r->cow != NULL)
		sift_scope_cow_key(r->cow, off, len, &key);
	return key;
}

static inline SiftScopeDue
sift_scope_refresh_tier(uint32 retired, uint32 bridged, uint32 pair_edits,
						uint64 added, uint64 kept, uint64 overlay_rows)
{
	if (retired > bridged || pair_edits > SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS ||
		(added > 0 && added >= (overlay_rows * 4 + 4) / 5))
		return SIFT_SCOPE_URGENT;
	if (pair_edits >= SIFT_SCOPE_DUE_PAIR_EDITS || retired > 1 ||
		(added > 0 && added >= Min(SIFT_SCOPE_DUE_MAX_ROWS, (kept + added + 49) / 50)))
		return SIFT_SCOPE_DUE;
	return SIFT_SCOPE_FRESH;
}

static inline bool
sift_scope_rebuild_cost(uint64 dirty_granules, uint64 live_granules, uint32 dirty_chunks, uint32 chunks)
{
	return chunks > 0 && 4 * dirty_granules > 3 * live_granules && 4 * dirty_chunks >= 3 * chunks;
}


int
main(void)
{
	SiftPart before = {.hdr = {.part_gen = 17}};
	SiftPart after = {.hdr = {.part_gen = 18}};
	ScopeChunkExtent reused = {.chunk_gen = 41,.header_blk = 101,.len = 4096};
	ScopeChunkExtent dirty = {.chunk_gen = 42,.header_blk = 104,.len = 4096};
	ScopeChunkReader first = {.part = &before,.nextents = 1,.extents = &reused};
	ScopeChunkReader second = {.part = &after,.nextents = 1,.extents = &reused};
	ScopeHotSubKey old_key = sift_scope_sub_key(&first, SIFT_SCOPE_EXTENT_BIT, 4096, 1, 2);
	ScopeHotSubKey new_key = sift_scope_sub_key(&second, SIFT_SCOPE_EXTENT_BIT, 4096, 3, 2);

	SIFT_CHECK(old_key.chunk_gen == new_key.chunk_gen && old_key.stream_id == new_key.stream_id && old_key.sub_idx == new_key.sub_idx);
	second.extents = &dirty;
	new_key = sift_scope_sub_key(&second, SIFT_SCOPE_EXTENT_BIT, 4096, 3, 2);
	SIFT_CHECK(old_key.chunk_gen != new_key.chunk_gen);
	ScopeCowDir *dir = palloc0(sift_scope_cow_size(1));

	dir->n = 1;
	dir->spans[0] = (ScopeCowSpan) {.off = 128,.len = 512,.part_gen = 12,.part_off = 64};
	second.cow = dir;
	new_key = sift_scope_sub_key(&second, 128, 512, 3, 2);
	SIFT_CHECK(new_key.chunk_gen == 12 && new_key.stream_id == 64);
	new_key = sift_scope_sub_key(&second, 128, 513, 3, 2);
	SIFT_CHECK(new_key.chunk_gen == 18 && new_key.stream_id == 3);
	pfree(dir);
	SIFT_CHECK(sift_scope_refresh_tier(0, 0, 1, 0, 100000000, 4000000) == SIFT_SCOPE_FRESH);
	SIFT_CHECK(sift_scope_refresh_tier(1, 1, 1023, 0, 80000000, 4000000) == SIFT_SCOPE_FRESH);
	SIFT_CHECK(sift_scope_refresh_tier(0, 0, 1024, 0, 100000000, 4000000) == SIFT_SCOPE_DUE);
	SIFT_CHECK(sift_scope_refresh_tier(0, 0, 2048, 0, 100000000, 4000000) == SIFT_SCOPE_DUE);
	SIFT_CHECK(sift_scope_refresh_tier(0, 0, 2049, 0, 100000000, 4000000) == SIFT_SCOPE_URGENT);
	SIFT_CHECK(sift_scope_refresh_tier(1, 0, 0, 0, 100000000, 4000000) == SIFT_SCOPE_URGENT);
	SIFT_CHECK(!sift_scope_rebuild_cost(151, 200, 1, 16));
	SIFT_CHECK(!sift_scope_rebuild_cost(150, 200, 12, 16));
	SIFT_CHECK(sift_scope_rebuild_cost(151, 200, 12, 16));
	/* Single-step reconcile never forces a full rebuild */
	SIFT_CHECK(!sift_scope_reconcile_should_rebuild(&(SiftScopeReconcileCost) {
		.changed_members = 16384, .total_members = 16384,
		.ckpt_pairs = 65536, .live_pairs = 98304, .live_rows = 32768,
		.steps = 1, .rebuild_steps = 1, .resume_diff = true
	}));
	/* Large replacement spanning many steps at small memory chooses rebuild */
	SIFT_CHECK(sift_scope_reconcile_should_rebuild(&(SiftScopeReconcileCost) {
		.changed_members = 16384, .total_members = 16384,
		.ckpt_pairs = 65536, .live_pairs = 98304, .live_rows = 32768,
		.steps = 14, .rebuild_steps = 4, .resume_diff = true
	}));
	/* Small ranged change over a large fact table stays on ranged reconcile */
	SIFT_CHECK(!sift_scope_reconcile_should_rebuild(&(SiftScopeReconcileCost) {
		.changed_members = 2000, .total_members = 16384,
		.ckpt_pairs = 32768, .live_pairs = 32768, .live_rows = 500000,
		.steps = 2, .rebuild_steps = 2, .resume_diff = true
	}));
	/* Resuming the checkpoint diff lowers re-diff cost at the crossover */
	SIFT_CHECK(!sift_scope_reconcile_should_rebuild(&(SiftScopeReconcileCost) {
		.changed_members = 1024, .total_members = 16384,
		.ckpt_pairs = 16384, .live_pairs = 16384, .live_rows = 110000,
		.steps = 3, .rebuild_steps = 3, .resume_diff = true
	}));
	SIFT_CHECK(sift_scope_reconcile_should_rebuild(&(SiftScopeReconcileCost) {
		.changed_members = 1024, .total_members = 16384,
		.ckpt_pairs = 16384, .live_pairs = 16384, .live_rows = 110000,
		.steps = 3, .rebuild_steps = 3, .resume_diff = false
	}));
	/* Longer reader fallback window (steps > rebuild_steps) tips toward rebuild */
	SIFT_CHECK(sift_scope_reconcile_should_rebuild(&(SiftScopeReconcileCost) {
		.changed_members = 12000, .total_members = 16384,
		.ckpt_pairs = 65536, .live_pairs = 65536, .live_rows = 10000000,
		.steps = 10, .rebuild_steps = 4, .resume_diff = true
	}));
	return 0;
}
