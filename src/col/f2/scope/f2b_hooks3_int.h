/*
 * col/f2/scope/f2b_hooks3_int.h - Shared prototypes and ABI asserts for
 * Wave 5A+ thin PG-runtime hooks and C-to-Rust trampolines.
 */
#ifndef SIFT_F2_SCOPE_F2B_HOOKS3_INT_H
#define SIFT_F2_SCOPE_F2B_HOOKS3_INT_H

#include "col/f2/scope/f2b_hooks2_int.h"

StaticAssertDecl(sizeof(SiftLineageLogHdr) == 16, "SiftLineageLogHdr Rust ABI parity");
StaticAssertDecl(sizeof(SiftLineageEventHdr) == 40, "SiftLineageEventHdr Rust ABI parity");
StaticAssertDecl(sizeof(SiftLineagePartRef) == 32, "SiftLineagePartRef Rust ABI parity");
StaticAssertDecl(sizeof(SiftLineageFoldedRow) == 24, "SiftLineageFoldedRow Rust ABI parity");
StaticAssertDecl(sizeof(SiftLineageEvent) == 96, "SiftLineageEvent Rust ABI parity");
StaticAssertDecl(sizeof(SiftLineageLog) == 40, "SiftLineageLog Rust ABI parity");
StaticAssertDecl(sizeof(SiftLineageFoldBuf) == 40, "SiftLineageFoldBuf Rust ABI parity");

/* Wave 5A Rust FFI entrypoints */
extern uint32 sift_rs_f2b_crc32c_shift_zeros(uint32 delta, uint64 len);
#ifdef SIFT_TESTING
extern void sift_rs_f2b_fast_flip_note(int64 spans, int64 bytes);
extern void sift_rs_f2b_fast_flip_stats_get(bool reset, int64 *out);
#endif
extern SiftStatus sift_rs_f2b_prebuildable(Relation rel, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_validate_one(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap, SiftManifestScopeRef *ref_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_lineage_fold_add(SiftLineageFoldBuf *buf, uint64 old_gen, uint64 tid, uint32 old_granule, uint16 old_row, uint16 flags, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_lineage_parse_bytes(char *raw, uint64 len, SiftLineageLog *log, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_lineage_read(Relation rel, SiftLineageLog *log, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_lineage_prepare(Relation rel, uint64 part_id, const char *inputs, Size stride, int32 nold, const SiftPartDesc *outputs, int32 nnew, bool pure_granule_order, uint64 dead_dropped, uint64 aborted_dropped, bool folded_deltas, const SiftLineageFoldBuf *fold_buf, SiftLineagePrepared *prep_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_lineage_attach_run(Relation rel, uint64 part_id, SiftTransformDraft *draft, const char *inputs, Size stride, int32 nold, const SiftPartDesc *outputs, int32 nnew, bool pure_granule_order, uint64 dead_dropped, uint64 aborted_dropped, bool folded_deltas, const SiftLineageFoldBuf *fold_buf, SiftLineagePrepared *prep, SiftManifestEdit *edit, SiftExtent **rel_ext, int32 *nrel, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_lineage_abort(Relation rel, SiftLineagePrepared *prep, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_lineage_has_folded(Relation rel, const uint64 *retired, uint32 nretired, bool deltas_only, uint64 *rows, bool *folded_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_lineage_retired_lossless(Relation rel, const SiftF2PartDiff *diff, const SiftF2ScopeParts *parts, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_scope_dependents(Relation rel, List **list_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_foreach_summary(Relation rel, void (*func)(const SiftScopeMeta *, void *), void *arg, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_commit_lineage_cas(Relation rel, SiftManifestScopeRef *new_ref, const SiftManifestScopeRef *old_ref, SiftExtent *rel_ext, int32 nrel, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_lineage_prune(Relation rel, SiftErrBuf *err);

extern SiftStatus sift_rs_f2b_v3_plan_diff(const SiftScopeMeta *old, const SiftManifestRead *mr, bool allow_skip, SiftV3DiffPlan *plan, SiftF2PartDiff *d, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_v3_runs_build(const SiftScopeMeta *old, const SiftManifestRead *mr, const uint64 *force_pids, uint32 nforce_pids, bool allow_lazy, SiftV3RunIndex *idx, bool **mr_dirty_out, uint64 *lazy_rows_out, uint32 *loaded_parts_out, uint32 *lazy_parts_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_lazy_slot_load(SiftF2ScopeParts *p, uint32 gidx, uint32 *g, SiftF2ScopeSlot **slot_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_v3_attach_lazy(SiftF2ScopeParts *p, const SiftScopeMeta *old, const SiftManifestRead *mr, bool *mr_dirty, uint64 lazy_rows, int32 slot_cap, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_checkpoint_diff(Relation heap, Relation owner, const SiftF2ScopeCfg *cfg, Snapshot snap, const SiftScopeMeta *old, bool write, uint32 limit, SiftF2sCkptDiff *out, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_checkpoint_diff_pairs(const SiftScopeStorage *storage, Relation heap, SiftF2Store *store, SiftF2ScopeCfg *cfg, Snapshot snap, const SiftScopeMeta *old, const SiftScopeRefreshBudget *rb, uint64 live_rows, uint64 rebuild_steps, SiftConnKeys *changed, SiftScopePairMap **edits_out, bool *ranged, const char **fallback_reason_out, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_refresh_parts(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *cfg, Snapshot snap, SiftScopePairMap *pm, const SiftManifestRead *mr, const SiftScopeMeta *old, const SiftF2PartDiff *diff, SiftF2ScopeParts **out_ptr, SiftErrBuf *err);

extern SiftStatus sift_rs_f2b_cfg(Relation rel, const SiftF2Store *store, int32 ord, SiftF2ScopeCfg *sc, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_cfg_validate_opt(int32 kind, const char *value, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_cfg_options(Relation base, const SiftF2Store *store, int32 ord, const SiftScopeOptions *options, SiftF2ScopeCfg *sc, bool missing_ok, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_cfg_attrs(Relation base, const SiftF2Store *store, const SiftF2ScopeCfg *cfg, bool is_route, bool with_time, Bitmapset **out_ptr, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_predicate_col(Relation rel, const SiftF2Store *store, AttrNumber att, int32 *leaf_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_predicate_init(const SiftF2ScopeParts *p, struct SiftScopePredicate **pred_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_predicate_want(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, bool *want, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_predicate_slab(SiftF2ScopeParts *p, const struct SiftRowBuf *rb, int32 row, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_predicate_filter(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftGranuleView *v, const uint16 *at, SiftScopeRows *r, bool *any_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_maps_sort_put(void *arg, const SiftScopeMapMeasure *m, uint64 count, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_maps_count(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, SiftF2sMapSink sink, void *arg, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_maps_sort(const SiftF2ScopeCfg *cfg, struct Tuplesortstate **out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_maps_pick(struct Tuplesortstate *sort, const SiftF2Store *store, SiftF2ScopeCfg *cfg, SiftScopeMapMeasures *maps, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_maps_from_p1(const SiftF2Store *store, const struct SiftBuildSharedCodecs *codecs, SiftF2ScopeCfg *cfg, SiftScopeMapMeasures *maps, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_maps_infer(SiftScopeCursor *scan, SiftF2ScopeCfg *cfg, SiftScopeMapMeasures *maps, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_maps_want(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, SiftMeasMask map_mask, bool *want, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_map_part_exact(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftScopeMapMeasure *m, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_granule_elems(Relation rel, SiftPart *part, uint32 g, const bool *want, int32 parent, int32 child, uint32 *n_out, SiftStrCell **cells_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_maps_slot_complete(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_maps_append(SiftF2ScopeParts *p, SiftScopeMapMeasures *maps, bool *ok_out, SiftErrBuf *err);

/* Wave 5A C hooks */
extern SiftStatus sift_f2b_hook_prebuildable_run(Relation rel, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_validate_one_run(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap, SiftManifestScopeRef *ref_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_fold_buf_grow(MemoryContext cx, SiftLineageFoldedRow *old_rows, Size bytes, SiftLineageFoldedRow **out_rows, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_lineage_read_run(Relation rel, SiftLineageLog *log, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_lineage_prepare_run(Relation rel, uint64 part_id, const char *inputs, Size stride, int32 nold, const SiftPartDesc *outputs, int32 nnew, bool pure_granule_order, uint64 dead_dropped, uint64 aborted_dropped, bool folded_deltas, const SiftLineageFoldBuf *fold_buf, SiftLineagePrepared *prep_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_lineage_attach_run(Relation rel, uint64 part_id, SiftTransformDraft *draft, const char *inputs, Size stride, int32 nold, const SiftPartDesc *outputs, int32 nnew, bool pure_granule_order, uint64 dead_dropped, uint64 aborted_dropped, bool folded_deltas, const SiftLineageFoldBuf *fold_buf, SiftLineagePrepared *prep, SiftManifestEdit *edit, SiftExtent **rel_ext, int32 *nrel, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_lineage_abort_run(Relation rel, SiftLineagePrepared *prep, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_lineage_has_folded_run(Relation rel, const uint64 *retired, uint32 nretired, bool deltas_only, uint64 *rows, bool *folded_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_lineage_retired_lossless_run(Relation rel, const SiftF2PartDiff *diff, const SiftF2ScopeParts *parts, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_scope_dependents_run(Relation rel, List **list_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_foreach_summary_run(Relation rel, void (*func)(const SiftScopeMeta *, void *), void *arg, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_commit_lineage_cas_run(Relation rel, SiftManifestScopeRef *new_ref, const SiftManifestScopeRef *old_ref, SiftExtent *rel_ext, int32 nrel, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_lineage_prune_run(Relation rel, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_v3_plan_diff_run(const SiftScopeMeta *old, const SiftManifestRead *mr, bool allow_skip, SiftV3DiffPlan *plan, SiftF2PartDiff *d, bool *ok_out, SiftErrBuf *err);
extern void sift_f2b_hook_v3_plan_diff_free(SiftV3DiffPlan *plan);
extern SiftStatus sift_f2b_hook_v3_runs_build_run(const SiftScopeMeta *old, const SiftManifestRead *mr, const uint64 *force_pids, uint32 nforce_pids, bool allow_lazy, SiftV3RunIndex *idx, bool **mr_dirty_out, uint64 *lazy_rows_out, uint32 *loaded_parts_out, uint32 *lazy_parts_out, SiftErrBuf *err);
extern void sift_f2b_hook_v3_runs_free(SiftV3RunIndex *idx);
extern SiftStatus sift_f2b_hook_lazy_slot_load_run(SiftF2ScopeParts *p, uint32 gidx, uint32 *g, SiftF2ScopeSlot **slot_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_v3_attach_lazy_run(SiftF2ScopeParts *p, const SiftScopeMeta *old, const SiftManifestRead *mr, bool *mr_dirty, uint64 lazy_rows, int32 slot_cap, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_checkpoint_diff_run(Relation heap, Relation owner, const SiftF2ScopeCfg *cfg, Snapshot snap, const SiftScopeMeta *old, bool write, uint32 limit, SiftF2sCkptDiff *out, bool *ok_out, SiftErrBuf *err);
extern void sift_f2b_hook_checkpoint_diff_free(SiftF2sCkptDiff *d);
extern SiftStatus sift_f2b_hook_checkpoint_diff_pairs_run(const SiftScopeStorage *storage, Relation heap, SiftF2Store *store, SiftF2ScopeCfg *cfg, Snapshot snap, const SiftScopeMeta *old, const SiftScopeRefreshBudget *rb, uint64 live_rows, uint64 rebuild_steps, SiftConnKeys *changed, SiftScopePairMap **edits_out, bool *ranged, const char **fallback_reason_out, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_refresh_parts_run(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *cfg, Snapshot snap, SiftScopePairMap *pm, const SiftManifestRead *mr, const SiftScopeMeta *old, const SiftF2PartDiff *diff, SiftF2ScopeParts **out_ptr, SiftErrBuf *err);
extern void sift_f2b_hook_refresh_parts_free(SiftF2ScopeParts *p);
extern bool sift_f2b_hook_cfg_plain_leaf(const SiftColDef *d);
extern int32 sift_f2b_hook_cfg_ring_kind(const SiftColDef *d);
extern bool sift_f2b_hook_cfg_measure_leaf(const SiftColDef *d);
extern bool sift_f2b_hook_cfg_key_order_leaf(const SiftF2Store *store, int32 leaf);
extern int32 sift_f2b_hook_cfg_nscopes(const SiftF2Store *store);
extern bool sift_f2b_hook_cfg_supported(Relation rel, const SiftF2Store *store, int32 ord);
extern bool sift_f2b_hook_cfg_kept(const SiftF2Store *store, const SiftScopeSpec *sp, int32 leaf);
extern SiftStatus sift_f2b_hook_cfg_build(Relation rel, const SiftF2Store *store, int32 ord, SiftF2ScopeCfg *sc, SiftErrBuf *err);
extern int32 sift_f2b_hook_cfg_fact_leaf(Relation base, const SiftF2Store *store, AttrNumber att);
extern SiftStatus sift_f2b_hook_cfg_validate_opt(int32 kind, const char *value, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cfg_options_run(Relation base, const SiftF2Store *store, int32 ord, const SiftScopeOptions *options, SiftF2ScopeCfg *sc, bool missing_ok, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cfg_attrs_run(Relation base, const SiftF2Store *store, const SiftF2ScopeCfg *cfg, bool is_route, bool with_time, Bitmapset **out_ptr, SiftErrBuf *err);
extern const SiftScopeMeasureOption *sift_f2b_hook_cfg_measure_option(const SiftF2ScopeCfg *cfg, int32 leaf);
extern bool sift_f2b_hook_cfg_map_selected(const SiftF2Store *store, const SiftF2ScopeCfg *cfg, int32 leaf);
extern const double *sift_f2b_hook_cfg_measure_cuts(const SiftF2ScopeCfg *cfg, int32 leaf);
extern SiftStatus sift_f2b_hook_cfg_predicate_col(Relation rel, const SiftF2Store *store, AttrNumber att, int32 *leaf_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cfg_predicate_init(const SiftF2ScopeParts *p, struct SiftScopePredicate **pred_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cfg_predicate_want(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, bool *want, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cfg_predicate_slab(SiftF2ScopeParts *p, const struct SiftRowBuf *rb, int32 row, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cfg_predicate_filter(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftGranuleView *v, const uint16 *at, SiftScopeRows *r, bool *any_out, SiftErrBuf *err);
extern int32 sift_f2b_hook_mm_key_leaf(const SiftF2Store *store, int32 val);
extern bool sift_f2b_hook_mm_possible(const SiftF2Store *store, const SiftF2ScopeCfg *cfg);
extern bool sift_f2b_hook_mm_reads(const SiftF2Store *store, const SiftF2ScopeCfg *cfg, int32 leaf);
extern void sift_f2b_hook_mm_bind_from(SiftF2ScopeCfg *cfg, const SiftF2Store *store, int32 from);
extern bool sift_f2b_hook_mm_bind(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeMapMeasures *maps);
extern bool sift_f2b_hook_mm_cuts_match(const SiftF2ScopeCfg *cfg, const SiftScopeMapMeasures *maps);
extern bool sift_f2b_hook_mm_of(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeMeta *meta);
extern bool sift_f2b_hook_mm_match(const SiftF2ScopeCfg *cfg, const List *maps);
extern SiftStatus sift_f2b_hook_mm_sort_put(void *arg, const SiftScopeMapMeasure *m, uint64 count, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_mm_count(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, SiftF2sMapSink sink, void *arg, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_mm_sort(const SiftF2ScopeCfg *cfg, struct Tuplesortstate **out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_mm_pick(struct Tuplesortstate *sort, const SiftF2Store *store, SiftF2ScopeCfg *cfg, SiftScopeMapMeasures *maps, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_mm_from_p1(const SiftF2Store *store, const struct SiftBuildSharedCodecs *codecs, SiftF2ScopeCfg *cfg, SiftScopeMapMeasures *maps, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_mm_infer(SiftScopeCursor *scan, SiftF2ScopeCfg *cfg, SiftScopeMapMeasures *maps, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_mm_want(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, SiftMeasMask map_mask, bool *want, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_mm_part_exact(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftScopeMapMeasure *m, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_mm_granule_elems(Relation rel, SiftPart *part, uint32 g, const bool *want, int32 parent, int32 child, uint32 *n_out, SiftStrCell **cells_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_mm_slot_complete(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_mm_append(SiftF2ScopeParts *p, SiftScopeMapMeasures *maps, bool *ok_out, SiftErrBuf *err);

/* Wave 5B ABI asserts + entrypoints + hooks (cow.c) */
StaticAssertDecl(sizeof(ScopeChunkExtent) == 24, "ScopeChunkExtent Rust ABI parity");
extern uint32 sift_rs_f2b_cow_root_crc(uint64 owner_gen, uint64 first_gen, const ScopeChunkExtent *exts, uint32 nextents);
extern uint64 sift_rs_f2b_cow_logical_to_phys(const ScopeCowSpan *spans, const uint64 *span_borrowed, uint32 nspans, uint64 borrowed_total, uint64 off);
extern SiftStatus sift_rs_f2b_obj_init(ScopeObjectOutput *obj, uint64 limit, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_obj_close(ScopeObjectOutput *obj, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_obj_append(void *arg, const void *bytes, uint64 len, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_obj_read(void *arg, uint64 off, uint64 len, void *dst, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_reserve_publication(const SiftScopeStorage *storage, uint64 started, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_write_object(const SiftScopeStorage *storage, int32 ord, ScopeObjectOutput *obj, uint64 gen_id, uint32 nkeys, uint32 smeta_flags, ScopeChunkReader *old_ctree, const bool *chunk_dirty, bool prebuilt, SiftPartDesc *part, uint64 started, SiftManifestScopeRef *ref_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_publish_borrowed_object(const SiftScopeStorage *storage, int32 ord, const SiftScopeMeta *old, ScopeObjectOutput *out, uint32 smeta_flags, bool allow_borrow, SiftManifestScopeRef *sref, SiftPartDesc *summary, uint64 started, bool *written_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_scope_root_read(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, ScopeChunkExtent **out, uint32 *count, uint32 *bytes_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_scope_extent_open(Relation rel, const ScopeChunkExtent *ext, SiftPart **part_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_scope_extent_read(ScopeChunkReader *r, uint64 off, uint64 len, void *dst, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_write_root_header(Relation rel, int32 ord, ScopeChunkReader *old, const ScopeChunkTreeHdr *tree, const char *hot, uint64 gen_id, uint32 nkeys, SiftManifestScopeRef *ref_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_move_chunk(Relation rel, int32 ord, uint32 slot, uint64 gen_id, BlockNumber header, BlockNumber cut, const SiftExtent *to, int32 nto, const SiftExtent *root_to, int32 nroot_to, bool *applied_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_scope_part_blocks(Relation rel, const SiftPart *part, const SiftPart *keep, bool owned_only, int32 *n, SiftExtent **ext_out, SiftErrBuf *err);

extern SiftStatus sift_f2b_hook_cow_obj_init(ScopeObjectOutput *o, uint64 lim, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cow_obj_close(ScopeObjectOutput *o, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cow_obj_append(void *a, const void *b, uint64 l, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cow_obj_read(void *a, uint64 o, uint64 l, void *d, SiftErrBuf *err);
extern uint64 sift_f2b_hook_cow_obj_limit(void);
extern SiftStatus sift_f2b_hook_cow_reserve_pub(const SiftScopeStorage *st, uint64 started, bool *ok, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cow_write_object_run(const SiftScopeStorage *st, int32 ord, ScopeObjectOutput *obj, uint64 gen, uint32 nk, uint32 fl, ScopeChunkReader *old, const bool *cd, bool preb, SiftPartDesc *pt, uint64 started, SiftManifestScopeRef *ref_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cow_publish_borrowed_run(const SiftScopeStorage *st, int32 ord, const SiftScopeMeta *old, ScopeObjectOutput *out, uint32 fl, bool ab, SiftManifestScopeRef *ref, SiftPartDesc *sm, uint64 started, bool *wr, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cow_root_read_run(Relation rel, const SiftPart *pt, const SiftSecDirEntry *sec, ScopeChunkExtent **out, uint32 *cnt, uint32 *bo, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cow_extent_open_run(Relation rel, const ScopeChunkExtent *ex, SiftPart **out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cow_extent_read_run(ScopeChunkReader *r, uint64 off, uint64 len, void *dst, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cow_write_root_hdr_run(Relation rel, int32 ord, ScopeChunkReader *old, const ScopeChunkTreeHdr *tr, const char *hot, uint64 gen, uint32 nk, SiftManifestScopeRef *out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cow_move_chunk_run(Relation rel, int32 ord, uint32 sl, uint64 gen, BlockNumber hdr, BlockNumber cut, const SiftExtent *to, int32 nto, const SiftExtent *rto, int32 nrto, bool *app_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cow_part_blocks_run(Relation rel, const SiftPart *part, const SiftPart *keep, bool oo, int32 *n, SiftExtent **out, SiftErrBuf *err);

#endif /* SIFT_F2_SCOPE_F2B_HOOKS3_INT_H */
