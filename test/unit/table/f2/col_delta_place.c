/*
 * test/unit/table/f2/col_delta_place.c - where the fold of a column delta chain finds the rows its records name (table/f2/col_delta/fold.c, place_rows): outputs that hold one address twice
 * are reported, with nothing written past the placement, whether the extra rows outnumber the addresses wanted or not.
 */

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"

#include "table/f2/col_delta/fold.c"

volatile sig_atomic_t InterruptPending = false;

enum { ROWS = 4 };

static SiftGranuleDesc dir[1] = {{.nrows = ROWS}};
static SiftTidIndexEntry tix[1] = {{.tid_min = 1,.tid_max = ROWS}};
static uint64 part_tids[2][ROWS] = {{1, 2, 3, 4}, {1, 2, 3, 4}};

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return parent;
}

SiftPart *
sift_part_open(Relation rel, BlockNumber header_blk, uint64 part_gen, uint32 part_id)
{
	SiftPart   *part = palloc0(sizeof(SiftPart));

	part->hdr.ngranules = 1;
	part->hdr.part_gen = part_gen;
	return part;
}

SiftGranuleDesc *
sift_part_granule_dir(Relation rel, const SiftPart *part)
{
	return dir;
}

const SiftSecDirEntry *
sift_part_section(const SiftPart *part, uint16 tag)
{
	return NULL;
}

void *
sift_part_read_section(Relation rel, const SiftPart *part, uint16 tag, uint64 *len)
{
	*len = sizeof(tix);
	return tix;
}

uint64 *
sift_part_read_tids(Relation rel, const SiftPart *part, const SiftGranuleDesc *d, uint32 g)
{
	return part_tids[part->hdr.part_gen];
}

/* Two outputs, each with every row of the addresses wanted (more rows than addresses), or with the first nwant of them */
static void
place_case(int nwant)
{
	SiftPartDesc out[2] = {{.part_gen = 0}, {.part_gen = 1}};
	uint64		want[ROWS] = {1, 2, 3, 4};
	Placement	pl;

	SIFT_CHECKF(!place_rows(NULL, 7, out, 2, want, nwant, &pl), "two rows of one address in %d wanted are reported", nwant);
	SIFT_CHECKF(pl.n <= nwant, "the placement holds at most the %d addresses wanted, not %d", nwant, pl.n);
	pfree(pl.v);
}

int
main(void)
{
	SiftPartDesc out[1] = {{.part_gen = 0}};
	uint64		want[ROWS] = {1, 2, 3, 4};
	Placement	pl;

	SIFT_CHECKF(place_rows(NULL, 7, out, 1, want, ROWS, &pl) && pl.n == ROWS, "one output places every row once");
	pfree(pl.v);
	for (int nwant = 1; nwant <= ROWS; nwant++)
		place_case(nwant);
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
extern void pgshim_unreached(const char *what) __attribute__((noreturn));
SiftColDeltaChainOut * sift_col_delta_chain_out_begin(Relation rel, const SiftPartitionEntry *entry, SiftColDeltaAnchor *anchor) { pgshim_unreached("sift_col_delta_chain_out_begin"); }
SiftColDeltaDiskChain * sift_col_delta_chain_out_disk(SiftColDeltaChainOut *o) { pgshim_unreached("sift_col_delta_chain_out_disk"); }
void sift_col_delta_chain_out_feed(SiftColDeltaChainOut *o, const SiftColDeltaCompactPlan *plan, const SiftColDeltaPageSource *src, FullTransactionId next, const SiftColDeltaRemap *remap) { pgshim_unreached("sift_col_delta_chain_out_feed"); }
void sift_col_delta_chain_out_free(SiftColDeltaChainOut *o) { pgshim_unreached("sift_col_delta_chain_out_free"); }
void sift_col_delta_chain_out_seal(SiftColDeltaChainOut *o) { pgshim_unreached("sift_col_delta_chain_out_seal"); }
const char * sift_col_delta_check_link(const char *page, int depth, BlockNumber prev) { pgshim_unreached("sift_col_delta_check_link"); }
void sift_col_delta_compact_plan_free(SiftColDeltaCompactPlan *plan) { pgshim_unreached("sift_col_delta_compact_plan_free"); }
void sift_col_delta_compact_stream(const SiftColDeltaPageSource *src, const uint64 *gens, int ngens, const uint64 *live, int nlive, const SiftColDeltaHorizon *hz, uint32 fold_limit, SiftColDeltaCompactPlan *plan) { pgshim_unreached("sift_col_delta_compact_stream"); }
const uint8 * sift_col_delta_decode_col(const uint8 *p, const uint8 *end, SiftColDeltaPatch *out) { pgshim_unreached("sift_col_delta_decode_col"); }
void sift_col_delta_disk_abort(SiftColDeltaDiskChain *d) { pgshim_unreached("sift_col_delta_disk_abort"); }
void sift_col_delta_disk_finish(SiftColDeltaDiskChain *d) { pgshim_unreached("sift_col_delta_disk_finish"); }
SiftColDeltaPageReader sift_col_delta_disk_reader(SiftColDeltaDiskReader *d) { pgshim_unreached("sift_col_delta_disk_reader"); }
bool sift_col_delta_fold_apply(SiftRowBuf *rb, int leaf, const SiftColDeltaPatch *p, const char **old_ref, uint32 *old_ref_len) { pgshim_unreached("sift_col_delta_fold_apply"); }
void sift_col_delta_fold_idx_add(SiftColDeltaFoldIdx *x, int gen, int page, uint32 seq, const SiftColDeltaEntryHdr *h) { pgshim_unreached("sift_col_delta_fold_idx_add"); }
const SiftColDeltaGranMap * sift_col_delta_fold_idx_gran(SiftColDeltaFoldIdx *x, int gen, uint32 granule_id, SiftColDeltaFoldPageFn page_fn, void *page_ctx, int npages, uint32 nrecords, bool tid_remap_only) { pgshim_unreached("sift_col_delta_fold_idx_gran"); }
bool sift_col_delta_fold_idx_gran_state(SiftColDeltaFoldIdx *x, int gen, uint32 granule_id, SiftColDeltaFoldPageFn page_fn, void *page_ctx, int npages, uint32 nrecords, uint64 *delta_cut, uint64 *hash_lo, uint64 *hash_hi, struct SiftGranuleColDigest **cols_out, uint32 *ncols_out) { pgshim_unreached("sift_col_delta_fold_idx_gran_state"); }
bool sift_col_delta_fold_idx_has_part(const SiftColDeltaFoldIdx *x, int gen) { pgshim_unreached("sift_col_delta_fold_idx_has_part"); }
SiftColDeltaFoldIdx * sift_col_delta_fold_idx_new(const uint64 *gens, int ngens, int npages) { pgshim_unreached("sift_col_delta_fold_idx_new"); }
uint64 sift_col_delta_fold_idx_part_digest(SiftColDeltaFoldIdx *x, int gen, SiftColDeltaFoldPageFn page_fn, void *page_ctx, int npages, uint32 nrecords) { pgshim_unreached("sift_col_delta_fold_idx_part_digest"); }
void sift_col_delta_fold_idx_reset(SiftColDeltaFoldIdx *x) { pgshim_unreached("sift_col_delta_fold_idx_reset"); }
SiftPartitionEntry sift_col_delta_fresh_entry(Relation rel, uint64 part_id, const uint8 *key_lo) { pgshim_unreached("sift_col_delta_fresh_entry"); }
SiftHorizonStatus sift_col_delta_horizon_status(void *ctx, TransactionId xid, FullTransactionId *fxid) { pgshim_unreached("sift_col_delta_horizon_status"); }
const char * sift_col_delta_page_check(const char *page) { pgshim_unreached("sift_col_delta_page_check"); }
SiftColDeltaPass * sift_col_delta_pass_begin(const uint64 *gens, int ngens, const uint64 *live, int nlive, const SiftColDeltaHorizon *hz, uint32 fold_limit) { pgshim_unreached("sift_col_delta_pass_begin"); }
SiftColDeltaClass sift_col_delta_pass_class(SiftColDeltaPass *pass, const uint8 *rec, uint32 seq, bool *settled, FullTransactionId *fxid) { pgshim_unreached("sift_col_delta_pass_class"); }
void sift_col_delta_pass_end(SiftColDeltaPass *pass) { pgshim_unreached("sift_col_delta_pass_end"); }
void sift_col_delta_patch_widen(SiftColDeltaPatch *p, uint8 scale) { pgshim_unreached("sift_col_delta_patch_widen"); }
void sift_col_delta_patches_all(SiftColDeltaPatchIter *it, const SiftColDeltaGranMap *gm) { pgshim_unreached("sift_col_delta_patches_all"); }
void sift_col_delta_recs_init(SiftColDeltaRecs *it, const uint8 *p, const uint8 *end) { pgshim_unreached("sift_col_delta_recs_init"); }
bool sift_col_delta_recs_next(SiftColDeltaRecs *it, const uint8 **rec, SiftColDeltaEntryHdr *h) { pgshim_unreached("sift_col_delta_recs_next"); }
const char * sift_col_delta_safe_cddir_open(Relation rel, const struct SiftPartitionEntry *entry, SiftColDeltaAnchor *anchor_out, SiftColDeltaDirEntry **entries, BlockNumber **dir_blks, int *ndir, bool *has_out) { pgshim_unreached("sift_col_delta_safe_cddir_open"); }
uint64 * sift_col_delta_sorted_gens(const SiftPartDesc *parts, int nparts) { pgshim_unreached("sift_col_delta_sorted_gens"); }
void sift_crash_point(SiftCrashPoint cp) { pgshim_unreached("sift_crash_point"); }
void sift_ext_vec_drain(SiftExtVec *v, SiftExtent **ext, int *n) { pgshim_unreached("sift_ext_vec_drain"); }
void sift_f2_pace_pages(uint64 npages) { pgshim_unreached("sift_f2_pace_pages"); }
void sift_f2_pace_pay(void) { pgshim_unreached("sift_f2_pace_pay"); }
SiftF2Store * sift_f2_store_open(Relation rel) { pgshim_unreached("sift_f2_store_open"); }
const char * sift_index_ident(Relation index) { pgshim_unreached("sift_index_ident"); }
SiftPartDesc * sift_manifest_read_parts(Relation rel, const SiftPartitionEntry *entry, int *nparts) { pgshim_unreached("sift_manifest_read_parts"); }
void sift_rowbuf_set_tid(SiftRowBuf *rb, int r, uint64 tid) { pgshim_unreached("sift_rowbuf_set_tid"); }
void sift_tbl_blob_release_ref(Relation rel, const char *ref_bytes, uint32 ref_len, struct SiftExtVec *release) { pgshim_unreached("sift_tbl_blob_release_ref"); }
void sift_xid_horizon_init(SiftXidHorizonCache *c, FullTransactionId horizon) { pgshim_unreached("sift_xid_horizon_init"); }
void sift_xlog_catch_release(SiftXlog *x, uint32 holdoff, Buffer extra) { pgshim_unreached("sift_xlog_catch_release"); }
