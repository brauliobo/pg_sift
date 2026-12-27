/*
 * test/unit/col/f2/build/stream_row_elems.c - col/f2/build/stream_write.c: a staged row whose array holds more elements than a granule is refused as a program limit before the writer
 * takes it, the first row of a granule included.
 */
#include "postgres.h"

#include "col/f2/build/stage_int.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static void
push_wide_row(void *arg)
{
	const SiftCellKind kinds[2] = {SIFT_CELL_INT, SIFT_CELL_INT};
	const int16 parent[2] = {-1, 0};
	SiftPartSpec spec = {.ncols = 2,.kinds = kinds,.parent = parent};
	uint32		estart[2] = {0, SIFT_GRANULE_ROWS + 1};
	StageColView cols[2] = {{.estart = estart}, {0}};
	StageSliceCursor cur = {.spec = &spec,.cols = cols};
	int16		groups[1] = {0};
	uint32		nelem[2] = {0};
	SiftRowBuf	rb = {.ngroups = 1,.groups = groups,.nelem = nelem};
	SiftPartStreamWriter w = {.gbuf = &rb};

	sift_part_stream_push_cursor_row(&w, &cur);
}

int
main(void)
{
	SIFT_CHECKF(!pgshim_try(push_wide_row, NULL) && pgshim_sqlstate == ERRCODE_PROGRAM_LIMIT_EXCEEDED &&
				strstr(pgshim_errmsg, "more than 8192 elements") != NULL, "a row of 8193 elements is refused: %s", pgshim_errmsg);
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void sift_bulk_begin(SiftPartBulkWriter *w, Relation rel) { pgshim_unreached("sift_bulk_begin"); }
void sift_bulk_extend(Relation rel, const SiftExtent *ext, int next) { pgshim_unreached("sift_bulk_extend"); }
Page sift_bulk_page(SiftPartBulkWriter *w, BlockNumber blk) { pgshim_unreached("sift_bulk_page"); }
void sift_bulk_run_end(SiftBulkRun *run) { pgshim_unreached("sift_bulk_run_end"); }
Page sift_bulk_run_page(SiftBulkRun *run) { pgshim_unreached("sift_bulk_run_page"); }
void sift_bulk_run_write(SiftBulkRun *run, BlockNumber blk, Page page) { pgshim_unreached("sift_bulk_run_write"); }
bool sift_col_meta_preagg_extrema(Relation rel) { pgshim_unreached("sift_col_meta_preagg_extrema"); }
void sift_daymask_add_granule(SiftDaymaskBuilder *b, const SiftColIn *col, int nrows) { pgshim_unreached("sift_daymask_add_granule"); }
bool sift_derived_list_add(SiftDerivedListBuild *b, uint32 g, const SiftColIn *cols, int nrows, const SiftDictEnc *const *dicts, uint64 bytes, const bool *selected) { pgshim_unreached("sift_derived_list_add"); }
void sift_f2_col_stats_granule(SiftColStatsBuilder *b, int c, const SiftColIn *col, int nrows, uint32 nnull, const SiftChunkRef *ref, const SiftDictEnc *dict) { pgshim_unreached("sift_f2_col_stats_granule"); }
void sift_f2_kll_add_col(SiftF2KllBuild *b, int slot, const SiftColIn *c, uint32 nrows) { pgshim_unreached("sift_f2_kll_add_col"); }
void sift_f2_marks_add_granule_sub(SiftKeyMarksBuilder *b, const SiftKeySpec *spec, const uint16 *key_cols, int time_col, const SiftColIn *gcols, int nrows) { pgshim_unreached("sift_f2_marks_add_granule_sub"); }
SiftKeyVal sift_f2_marks_cell_val(const SiftColIn *c, int row) { pgshim_unreached("sift_f2_marks_cell_val"); }
void sift_f2_mstats_granule(SiftMStatsBuilder *mb, const SiftColIn *cols, int nc, int nrows) { pgshim_unreached("sift_f2_mstats_granule"); }
void sift_fsm_alloc_bulk_extent(Relation rel, uint32 want_blocks, SiftExtent *out, struct SiftBulkRun **run_out) { pgshim_unreached("sift_fsm_alloc_bulk_extent"); }
SiftGranuleDesc sift_granule_assemble_buf(SiftPartBuf *out, const SiftGranuleIn *in, const SiftPartBuf *bodies, const SiftChunkRef *refs) { pgshim_unreached("sift_granule_assemble_buf"); }
void sift_granule_chunk_put_buf(SiftPartBuf *body, SiftChunkRef *ref, const SiftGranuleIn *in, int c) { pgshim_unreached("sift_granule_chunk_put_buf"); }
void sift_key_marks_add(SiftKeyMarksBuilder *b, const SiftKeyVal *first, const SiftKeyVal *last) { pgshim_unreached("sift_key_marks_add"); }
void sift_key_marks_add_sub(SiftKeyMarksBuilder *b, const SiftKeyVal *first, const SiftKeyVal *last, int64 time_min, int64 time_max) { pgshim_unreached("sift_key_marks_add_sub"); }
int sift_key_tuple_cmp(const SiftKeySpec *spec, const SiftKeyVal *a, const SiftKeyVal *b) { pgshim_unreached("sift_key_tuple_cmp"); }
uint16 sift_meta_resolve_minor(Relation rel) { pgshim_unreached("sift_meta_resolve_minor"); }
void sift_page_init_part(Page page, SiftPageType type, uint64 gen, uint32 part_id) { pgshim_unreached("sift_page_init_part"); }
void sift_part_agg_totals_add_granule(SiftAggTotalsBuilder *b, uint32 g, int cnt, int nc, const SiftColIn *gcols) { pgshim_unreached("sift_part_agg_totals_add_granule"); }
SiftAggTotalsBuilder *sift_part_agg_totals_begin(int nc, const SiftColIn *cols, uint32 ng_hint) { pgshim_unreached("sift_part_agg_totals_begin"); }
uint16 sift_part_write_version(Relation rel, uint32 fmt21_flags) { pgshim_unreached("sift_part_write_version"); }
bool sift_preagg_v2_add_granule(SiftPreaggBuild *b, uint32 g, const SiftColIn *cols, int nrows, const SiftDictEnc *const *dicts, uint64 granule_bytes) { pgshim_unreached("sift_preagg_v2_add_granule"); }
SiftPreaggBuild * sift_preagg_v2_begin(const SiftPreaggPlan *plan, uint32 ngranules, SiftPreaggBudget *budget) { pgshim_unreached("sift_preagg_v2_begin"); }
void sift_preagg_v2_grow(SiftPreaggBuild *b, uint32 new_ng) { pgshim_unreached("sift_preagg_v2_grow"); }
bool sift_preagg_v2_plan(const SiftRows *rows, const SiftDictEnc *const *dicts, const int *gstart, int ng, SiftPreaggPlan *plan) { pgshim_unreached("sift_preagg_v2_plan"); }
void sift_promo_zone(const SiftColPromo *pm, const SiftColIn *col, int n, SiftZone *z) { pgshim_unreached("sift_promo_zone"); }
void sift_range_zone_build(SiftPartBuf *out, uint32 g, int nrows, const struct SiftColIn *cols, int ncols, const Oid *types) { pgshim_unreached("sift_range_zone_build"); }
void sift_rowbuf_add(SiftRowBuf *rb, uint64 tid, uint32 xmin, uint32 cmin, SubTransactionId subxid, const uint8 *key, const SiftCell *cells, const SiftCell *const *elem) { pgshim_unreached("sift_rowbuf_add"); }
bool sift_rowbuf_cluster_gated(SiftRowBuf *rb, const SiftPartSpec *spec, SiftCompressTier tier, SiftClusterGate *gate) { pgshim_unreached("sift_rowbuf_cluster_gated"); }
void sift_rowbuf_reserve_child(SiftRowBuf *rb, int c, uint32 extra) { pgshim_unreached("sift_rowbuf_reserve_child"); }
SiftRows sift_rowbuf_rows(SiftRowBuf *rb, SiftColIn *cols, const SiftPartSpec *spec) { pgshim_unreached("sift_rowbuf_rows"); }
void sift_sbbf_hash_bytes(void) { pgshim_unreached("sift_sbbf_hash_bytes"); }
void sift_sbbf_hash_i64(void) { pgshim_unreached("sift_sbbf_hash_i64"); }
void sift_sbbf_insert(void *blocks, uint32 nblocks, uint64 hash) { pgshim_unreached("sift_sbbf_insert"); }
void sift_sbbf_nblocks(void) { pgshim_unreached("sift_sbbf_nblocks"); }
uint32 sift_shared_dict_code(const SiftBuildSharedCodecs *sc, int col, const char *s, uint32 len) { pgshim_unreached("sift_shared_dict_code"); }
char * sift_str_arena_copy(SiftStrArena *a, const char *s, uint32 len) { pgshim_unreached("sift_str_arena_copy"); }
void sift_str_arena_free(SiftStrArena *a) { pgshim_unreached("sift_str_arena_free"); }
void sift_uniq_filter_add_cols(SiftUniqFilterBuild *b, const SiftColIn *cols, int ncols, uint32 nrows) { pgshim_unreached("sift_uniq_filter_add_cols"); }
FullTransactionId sift_xid_to_fxid(TransactionId xid) { pgshim_unreached("sift_xid_to_fxid"); }
