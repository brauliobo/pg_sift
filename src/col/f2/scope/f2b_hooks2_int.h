/*
 * col/f2/scope/f2b_hooks2_int.h - Shared prototypes and ABI asserts for
 * Wave 3C+ thin PG-runtime hooks and C-to-Rust trampolines.
 */
#ifndef SIFT_F2_SCOPE_F2B_HOOKS2_INT_H
#define SIFT_F2_SCOPE_F2B_HOOKS2_INT_H

#include "col/f2/scope/f2b_hooks_int.h"
#include "col/f2/scope/f2b_rs_ffi.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/cube/absorbed.h"
#include "col/f2/cube/part_contrib.h"
#include "col/f2/scope/budget.h"
#include "col/keystore/keystore.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/col_delta/io.h"

#define F2B_CALL(rel, fn, ...) SIFT_RS_CALL(rel, fn(__VA_ARGS__, &_sift_eb))

StaticAssertDecl(sizeof(SiftScopeNewPart) == 32, "SiftScopeNewPart Rust ABI parity");
StaticAssertDecl(sizeof(SiftF2PartDiff) == 112, "SiftF2PartDiff Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeRefreshBudget) == 72, "SiftScopeRefreshBudget Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeAbsorbedCell) == 24, "SiftScopeAbsorbedCell Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeRowHit) == 16, "SiftScopeRowHit Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeRowHits) == 16, "SiftScopeRowHits Rust ABI parity");

struct SiftF2Mem
{
	SiftKeyMap *map;
	Oid			store_oid;
	SiftKeyStore *store;
	int			holds;
};
StaticAssertDecl(sizeof(SiftF2Mem) == 32, "SiftF2Mem Rust ABI parity");

/* Wave 3C Rust FFI entrypoints */
extern SiftStatus sift_rs_f2b_part_shape(Relation rel, const SiftPartDesc *d, uint32 part_id, uint32 *ngranules, uint64 *nrows, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_diff_parts_with_mode(Relation rel, const SiftScopeMeta *old, const SiftManifestRead *mr, bool allow_v3_skip, SiftF2PartDiff *d, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_refresh_budget_attach(SiftScopeRefreshBudget *rb, ScopeObjectOutput *obj, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_input_slice_budget(Relation rel, const SiftScopeInput *full, const SiftManifestRead *mr, uint64 cap, bool *partial_out, uint32 *total_out, SiftScopeInput **out_ptr, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_request_refresh(Relation rel, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_mem_open(Relation heap, Relation index, const SiftF2Store *store, const SiftF2ScopeCfg *sc, bool write, SiftF2Mem **out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_mem_hold(SiftF2Mem *mem, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_mem_release(SiftF2Mem *mem, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_mem_bytes(SiftF2Mem *mem, int64 code, uint32 *len, const char **out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_mem_ints(SiftF2Mem *mem, const SiftGranuleView *v, int32 leaf, const uint16 *at, uint32 n, const uint8 **nulls_out, const int64 **codes_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_mem_translate_stored(const SiftF2ScopeCfg *sc, const int64 *words, uint32 nwords, int64 **changed, uint32 *nchanged, uint32 limit, bool *all_stored, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_mem_translate_transient(const SiftF2ScopeCfg *sc, const int64 *words, uint32 nwords, int64 **changed, uint32 *nchanged, uint32 limit, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_mem_translate(const SiftF2ScopeCfg *sc, int64 **changed, uint32 *nchanged, uint32 limit, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_mem_slab(const SiftF2ScopeCfg *sc, const struct SiftRowBuf *rb, int32 r, int64 *member_out, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_owns_cell(SiftF2Scope *sc, const SiftF2ScopeCell *member, int64 key, bool *owns_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_absorb(SiftF2ScopeParts *p, Relation rel, const SiftF2PartDiff *diff, SiftScopeRowHits *hits, SiftScopeAbsorbed **out_ptr, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_moved(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint64 *rows, uint32 n, SiftScopeRowHits *hits, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_parts_meta(SiftF2ScopeParts *p, const SiftScopeMeta *meta, SiftErrBuf *err);
extern uint32 sift_rs_f2b_without_absorbed(const SiftF2ScopeParts *p, const SiftF2ScopeSlot *s, uint32 g, uint16 *rows, uint32 n);
extern SiftStatus sift_rs_f2b_exclude_absorbed(const SiftF2ScopeParts *p, const SiftF2ScopeSlot *s, uint32 g, const uint16 *at, uint32 n, SiftScopeRows *r, SiftErrBuf *err);
extern void sift_rs_f2b_view_source(SiftF2ScopeParts *p, int32 view, SiftScopeGranSource *out);
extern SiftStatus sift_rs_f2b_absorbed_verify(Relation index, Relation base, const SiftScopeMeta *m, SiftErrBuf *err);
extern void sift_rs_f2b_patch_counted(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const uint16 *at, uint32 n, SiftMeasMask meas_mask, SiftScopeRows *r);
extern SiftStatus sift_rs_f2b_gran_counted(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftColDeltaGranMap *gm, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_absorb_deltas(SiftF2ScopeParts *p, SiftScopeAbsorbed *a, uint64 horizon, SiftScopeRowHits *hits, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_diff_deltas(Relation rel, const SiftF2Store *store, const SiftF2ScopeCfg *sc, const SiftScopeMeta *old, const SiftManifestRead *mr, SiftF2PartDiff *d, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_plan_deltas_unread(Relation base, Relation index, const SiftScopeMeta *meta, const SiftPlanSnapshot *plan, uint64 min_absorb, bool *unread_out, SiftErrBuf *err);

/* Wave 3C C hooks */
extern int32 sift_f2b_hook_temp_file_limit(void);
extern void sift_f2b_hook_budget_bind_spec(SiftScopeBuildSpec *spec, uint64 work, SiftScopePoolBudget *pb, uint64 pl, uint64 tb, uint64 res);
extern void sift_f2b_hook_budget_member_cap_env(uint64 *base_cap_out);
extern uint64 sift_f2b_hook_budget_limit_or_members(uint64 val);
extern uint64 sift_f2b_hook_budget_pair_cap_base(void);
extern SiftStatus sift_f2b_hook_budget_attach(ScopeObjectOutput *obj, uint64 pl, SiftScopePoolBudget *pb, SiftErrBuf *err);
extern void sift_f2b_hook_budget_log_slice(uint32 take, uint32 total, uint64 bytes, uint64 cap, bool is_build);
extern SiftStatus sift_f2b_hook_input_slice_budget_run(Relation rel, const SiftScopeInput *full, const SiftManifestRead *mr, uint64 cap, bool *partial_out, uint32 *total_out, SiftScopeInput **out_ptr, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_request_refresh_run(Relation rel, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_part_shape_run(Relation rel, const SiftPartDesc *d, uint32 part_id, uint32 *ng, uint64 *nr, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_diff_parts_run(Relation rel, const SiftScopeMeta *old, const SiftManifestRead *mr, bool allow_v3_skip, SiftF2PartDiff *d, SiftErrBuf *err);
extern bool sift_f2b_hook_mem_leaf(const SiftColDef *d);
extern SiftStatus sift_f2b_hook_mem_open_init(Relation heap, Relation index, const SiftF2Store *store, const SiftF2ScopeCfg *sc, bool write, SiftKeyMap **map_out, Oid *store_oid_out, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_mem_hold_open(Oid store_oid, SiftKeyStore **store_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_mem_release_close(SiftKeyStore *store, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_mem_bytes_run(SiftF2Mem *mem, int64 code, uint32 *len_out, const char **ptr_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_mem_code_lookup(const SiftF2Mem *mem, const char *s, uint32 len, int64 *code_out, bool *found_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_mem_read_strs(const SiftGranuleView *v, int32 leaf, const uint16 *at, uint32 n, SiftStrCell *cells, SiftErrBuf *err);
extern void sift_f2b_hook_mem_log_cache(uint32 n, uint32 lookups, uint32 hits);
extern SiftF2Mem *sift_f2b_hook_cfg_mem(const SiftF2ScopeCfg *sc);
extern SiftStatus sift_f2b_hook_keystore_word_codes(SiftKeyStore *store, const int64 *words, uint32 nwords, int64 **m_io, uint32 *n_io, uint32 *cap_io, bool *matched_out, uint32 limit, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_keymap_bytes(SiftKeyMap *map, int64 code, uint32 *len_out, const char **ptr_out, SiftErrBuf *err);
extern void sift_f2b_hook_mem_slab_cell(const SiftF2ScopeCfg *sc, const struct SiftRowBuf *rb, int32 r, bool *is_null_out, int64 *int_val_out, const char **str_ptr_out, uint32 *str_len_out, SiftF2Mem **mem_out);
extern void sift_f2b_hook_owns_cell_info(const SiftF2Scope *sc, SiftF2Mem **mem_out);
extern SiftStatus sift_f2b_hook_sc_entity_owns(SiftF2Scope *sc, int64 code, int64 key, bool *owns_out, SiftErrBuf *err);
extern uint64 sift_f2b_hook_absorbable_rows(const SiftPartDesc *d, const SiftScopeAbsorbed *a, uint64 horizon);
extern SiftStatus sift_f2b_hook_absorb_run(SiftF2ScopeParts *p, Relation rel, const SiftF2PartDiff *diff, SiftScopeRowHits *hits, SiftScopeAbsorbed **out_ptr, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_moved_run(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint64 *rows, uint32 n, SiftScopeRowHits *hits, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_parts_meta_run(SiftF2ScopeParts *p, const SiftScopeMeta *meta, SiftErrBuf *err);
extern const SiftScopeAbsorbed *sift_f2b_hook_view_absorbed(const SiftF2ScopeParts *p);
extern bool sift_f2b_hook_view_counts_cells(const SiftF2ScopeParts *p, const SiftF2ScopeSlot *s);
extern const uint16 *sift_f2b_hook_absorbed_rows_get(const SiftF2ScopeParts *p, const SiftF2ScopeSlot *s, uint32 g, uint32 *n_out);
extern void sift_f2b_hook_exclude_absorbed_info(const SiftF2ScopeParts *p, const SiftF2ScopeSlot *s, uint32 g, SiftScopeRows *r, int32 *view_out, const uint16 **a_out, uint32 *na_out, const uint16 **t_out, uint32 *nt_out, const uint16 **m_out, uint32 *nm_out, uint8 **ex_out);
extern void sift_f2b_hook_rows_set_excluded(SiftScopeRows *r, uint8 *ex);
extern void sift_f2b_hook_view_source_init(SiftF2ScopeParts *p, int32 view, SiftScopeGranSource *out);
extern SiftStatus sift_f2b_hook_absorbed_verify_run(Relation index, Relation base, const SiftScopeMeta *m, SiftErrBuf *err);
extern void sift_f2b_hook_patch_counted_info(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, int32 *base_meas_out, uint32 *nc_out, const SiftScopeAbsorbedCell **cells_out);
extern void sift_f2b_hook_patch_counted_meas_ptrs(SiftF2ScopeParts *p, SiftScopeRows *r, int32 m, int16 *att_out, uint64 **meas_out, uint8 **null_out);
extern SiftStatus sift_f2b_hook_gran_counted_run(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftColDeltaGranMap *gm, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_absorb_deltas_run(SiftF2ScopeParts *p, SiftScopeAbsorbed *a, uint64 horizon, SiftScopeRowHits *hits, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_diff_deltas_run(Relation rel, const SiftF2Store *store, const SiftF2ScopeCfg *sc, const SiftScopeMeta *old, const SiftManifestRead *mr, SiftF2PartDiff *d, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_plan_deltas_unread_run(Relation base, Relation index, const SiftScopeMeta *meta, const SiftPlanSnapshot *plan, uint64 min_absorb, bool *unread_out, SiftErrBuf *err);

/* FFI ABI asserts + entrypoints + hooks */
#include "col/f2/cube/list_cube.h"
#include "col/f2/scope/list_cube.h"
#include "col/f2/scope/map_meas.h"
StaticAssertDecl(sizeof(SiftScopeListCubeGroup) == 22, "SiftScopeListCubeGroup Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeStorage) == 40, "SiftScopeStorage Rust ABI parity");

extern SiftStatus sift_rs_f2b_maps_decode(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftGranuleView *v, const uint16 *at, SiftMeasMask map_mask, SiftScopeRows *r, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_list_cube_attach(SiftScopeCursor *scan, SiftScopeBuild *b, bool legacy_f2, int32 excl_leaf, uint32 first, uint32 end, uint32 key_shard_id, uint32 key_shard_n, StringInfo buf, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_list_cube_layout(const SiftScopeMeta *meta, SiftF2ScopeLayout *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_member_mask(void *arg, const int64 *members, uint32 n, uint32 first, uint32 ng, bool *keep, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_member_cube(void *arg, int64 member, SiftScopeSpan span, SiftScopeCubeAcc *out, bool *has_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_span_rows(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, SiftScopeRows *r, const uint16 *gone, uint32 ngone, const uint8 **dead, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_snapshot(Relation rel, uint64 *version, SiftScopeInput **out_ptr, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_capture(SiftScopeCursor *scan, const SiftManifestRead *mr, uint32 flags, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_cursor_close(SiftScopeCursor *scan, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_cursor_part(SiftScopeCursor *scan, uint32 i, SiftF2ScopeParts **out_ptr, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_cursor_find(SiftScopeCursor *scan, uint32 g, uint32 *idx_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_cursor_begin_pass(SiftScopeCursor *scan, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_scan(SiftScopeCursor *scan, SiftScopeBuild *b, int32 excl_leaf, const struct SiftScopeDimPlan *dims, uint32 first, uint32 end, SiftMemTracker *mem, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_storage_ref(const SiftScopeStorage *storage, const SiftPlanSnapshot *base, int32 ord, const SiftManifestScopeRef **ref_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_storage_open(const SiftScopeStorage *storage, int32 ord, SiftScopeMeta *meta, uint32 flags, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_storage_publish(const SiftScopeStorage *storage, SiftManifestScopeRef *sref, const SiftManifestScopeRef *expected, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_write_sections(Relation rel, int32 ord, const SiftSecInput *sec, int32 nsec, uint64 gen_id, uint32 nkeys, SiftPartDesc *part, SiftManifestScopeRef *ref_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_expect_refs(Relation rel, int32 nscope, SiftManifestScopeRef **out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_commit_scopes(Relation rel, SiftManifestScopeRef *refs, int32 nrefs, volatile bool *committed, bool *released_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_commit_scopes_cas(Relation rel, SiftManifestScopeRef *refs, const SiftManifestScopeRef *expect, int32 nrefs, bool *applied_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_readiness_memo(Relation rel, Snapshot snap, int32 *status_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_derived_readiness(Relation base, Relation summary, Snapshot snap, int32 *status_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_relocate_tail(Relation index, const SiftDerivedLedger *previous, struct SiftUncommittedGuard *guard, uint64 skip_gen_from, bool *moved_out, SiftErrBuf *err);

extern void sift_f2b_hook_map_rows_meta(const SiftF2ScopeParts *p, const SiftScopeRows *r, int32 *nmaps, const SiftScopeMapMeasure **ent, SiftMeasMask *fm, uint32 *rn, int32 *bm, SiftMeasMask *pm, int32 *tl, int64 *tu);
extern SiftStatus sift_f2b_hook_map_parent_phys(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftScopeMapMeasure *m, const SiftGranuleView *v, int32 *parent, int32 *g, int32 *k, int32 *val, bool *is_pd, bool *has_phys, SiftErrBuf *err);
extern void sift_f2b_hook_rows_set_meas(SiftScopeRows *r, uint16 slot, int64 *out, uint8 *nulls);
extern SiftStatus sift_f2b_hook_map_decode_group_prep(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftGranuleView *v, int32 parent, int32 key, uint32 **eoff, uint32 *ne, bool *hc, bool *ipd, uint32 **code, bool **kn, SiftStrCell **keys, SiftGranuleDict *gd, const MapDispatch **pd, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_map_decode_val_col(const SiftGranuleView *v, int32 val_col, bool is_float, int64 *values, bool *nulls, SiftErrBuf *err);
extern void sift_f2b_hook_map_log_probes(bool is_codes, uint32 nslots, uint32 elements, uint64 probes);
extern bool sift_f2b_hook_map_slab_check_exact(const SiftF2ScopeParts *p, const struct SiftRowBuf *rb, const SiftScopeMapMeasure *m, const SiftScopeSpan *span);
extern bool sift_f2b_hook_map_slab_check_complete(const SiftF2ScopeParts *p, const struct SiftRowBuf *rb, const SiftScopeSpan *span);
extern void sift_f2b_hook_map_slab_eval(const SiftF2ScopeParts *p, const struct SiftRowBuf *rb, int32 row, int32 m, int64 *value, uint8 *isnull);
extern uint16 sift_f2b_hook_list_cube_detect(const SiftF2Store *store, const SiftF2ScopeCfg *cfg, SiftScopeListCubeGroup *groups);
extern SiftStatus sift_f2b_hook_list_cube_attach_run(SiftScopeCursor *scan, SiftScopeBuild *b, int32 excl_leaf, uint32 first, uint32 end, uint32 key_shard_id, uint32 key_shard_n, StringInfo buf, SiftErrBuf *err);
extern bool sift_f2b_hook_list_cube_clean(const SiftF2Scope *sc);
extern SiftStatus sift_f2b_hook_list_cube_layout_run(const SiftScopeMeta *meta, SiftF2ScopeLayout *out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_member_mask_run(SiftF2ScopeParts *p, const int64 *members, uint32 n, uint32 first, uint32 ng, bool *keep, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_members_cubes_batch_run(SiftF2ScopeParts *p, const int64 *members, uint32 n, SiftScopeSpan span, SiftScopeCubeAcc *out, bool *has, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_span_rows_decode_time(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const SiftScopeRows *r, SiftScopeSpan *span_out, uint32 *tn_out, const int64 **time_out, const uint8 **time_null_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_span_rows_decode_rest(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, SiftScopeRows *r, const uint16 *at, uint32 n, int64 *time, uint8 *time_null, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_snapshot_run(Relation rel, uint64 *version, SiftScopeInput **out_ptr, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_capture_run(SiftScopeCursor *scan, const SiftManifestRead *mr, uint32 flags, SiftErrBuf *err);
extern void sift_f2b_hook_cursor_source(SiftScopeCursor *scan);
extern SiftStatus sift_f2b_hook_cursor_close_run(SiftScopeCursor *scan, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cursor_part_run(SiftScopeCursor *scan, uint32 i, SiftF2ScopeParts **out_ptr, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cursor_find_run(SiftScopeCursor *scan, uint32 g, uint32 *idx_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cursor_begin_pass_run(SiftScopeCursor *scan, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_scan_run(SiftScopeCursor *scan, SiftScopeBuild *b, int32 excl_leaf, const struct SiftScopeDimPlan *dims, uint32 first, uint32 end, SiftMemTracker *mem, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_storage_ref_run(const SiftScopeStorage *storage, const SiftPlanSnapshot *base, int32 ord, const SiftManifestScopeRef **ref_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_storage_open_ref(Relation summaries, const SiftManifestScopeRef *sref, SiftScopeMeta *meta, uint32 flags, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_write_sections_run(Relation rel, int32 ord, const SiftSecInput *sec, int32 nsec, uint64 gen_id, uint32 nkeys, SiftPartDesc *part, SiftManifestScopeRef *ref_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_read_manifest_scopes(Relation rel, SiftManifestScopeRef **old_out, int32 *n_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_commit_scopes_run(Relation rel, SiftManifestScopeRef *refs, int32 nrefs, volatile bool *committed, bool *released_out, SiftErrBuf *err);
extern void sift_f2b_hook_release_made_quiet(Relation rel, SiftManifestScopeRef *refs, int32 nrefs);
extern SiftStatus sift_f2b_hook_commit_scopes_cas_run(Relation rel, SiftManifestScopeRef *refs, const SiftManifestScopeRef *expect, int32 nrefs, bool *applied_out, SiftErrBuf *err);
extern void sift_f2b_hook_readiness_env(Relation base, Relation summary, Snapshot snap, bool *is_ser, bool *is_mvcc, bool *has_memo, uint64 *plan_epoch, Oid *base_oid, Oid *sum_oid, uint64 *inval, CommandId *cid, CommandId *snap_cid);
extern SiftStatus sift_f2b_hook_readiness_eval_uncached(Relation base, Relation summary, Snapshot snap, int32 *status_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_base_readiness(Relation base, Snapshot snap, int32 *status_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_relocate_tail_run(Relation index, const SiftDerivedLedger *previous, struct SiftUncommittedGuard *guard, uint64 skip_gen_from, bool *moved_out, SiftErrBuf *err);

/* Wave 4B part 1 ABI asserts + entrypoints + hooks */
#include "col/api/predicate.h"
#include "col/f2/f2.h"
#include "col/f2/scope/dims_int.h"
#include "col/f2/scope/lineage.h"
StaticAssertDecl(sizeof(SiftLineageGranMap) == 32, "SiftLineageGranMap Rust ABI parity");
StaticAssertDecl(sizeof(ScopeGenerationRunV3) == 24, "ScopeGenerationRunV3 Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeGenSwap) == 16, "SiftScopeGenSwap Rust ABI parity");
StaticAssertDecl(sizeof(SiftHandoffExtra) == 32, "SiftHandoffExtra Rust ABI parity");
StaticAssertDecl(sizeof(SiftHandoffRemap) == 88, "SiftHandoffRemap Rust ABI parity");
StaticAssertDecl(sizeof(SiftDimStrItem) == 24, "SiftDimStrItem Rust ABI parity");
StaticAssertDecl(sizeof(SiftDimStrVec) == 40, "SiftDimStrVec Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeDimDesc) == 24, "SiftScopeDimDesc Rust ABI parity");
StaticAssertDecl(sizeof(SiftDimCand) == 248, "SiftDimCand Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeDimPlan) == 32, "SiftScopeDimPlan Rust ABI parity");
StaticAssertDecl(sizeof(SiftEntRoutePartTriple) == 12, "SiftEntRoutePartTriple Rust ABI parity");
StaticAssertDecl(sizeof(SiftEntRoutePartsHdr) == 16, "SiftEntRoutePartsHdr Rust ABI parity");

extern SiftStatus sift_rs_f2b_lineage_plan_remap(const SiftScopeMeta *old, const SiftF2PartDiff *diff, const SiftLineageLog *log, SiftHandoffAffPart *aff, uint32 naff, uint32 naff_runs, ScopeGenerationRunV3 *runs, const SiftGenMap *part_to_aff, const SiftU64Set *retired_set, const SiftU64Set *added_set, uint64 read_bloom, SiftHandoffRemap *out, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_dim_plan_unpack(uint32 n, const uint32 *lens, char *data, SiftScopeDimPlan *plan, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_dim_plan_write_fs(FileSet *fs, const char *name, const SiftScopeDimPlan *plan, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_dim_plan_read_fs(FileSet *fs, const char *name, uint32 n, Size dbytes, SiftScopeDimPlan *plan, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_dims_finalize(SiftDimCand *raw, uint32 nraw, SiftF2ScopeCfg *cfg, SiftScopeBuildSpec *spec, SiftScopeDimPlan *plan, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_dims_from_p1(const SiftF2Store *store, const struct SiftBuildSharedCodecs *codecs, SiftF2ScopeCfg *cfg, int32 excl_leaf, SiftScopeBuildSpec *spec, SiftScopeDimPlan *plan, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_dims_hold(SiftF2ScopeParts *p, const SiftF2ScopeCfg *cfg, const SiftScopeBuildSpec *spec, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_dims_layout(const SiftF2Store *store, const SiftScopeMeta *meta, SiftF2ScopeLayout *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_handoff_rewrite_ent_route(SiftScopeWrite *out, const SiftScopeSection *old_sec, const SiftScopeHandoffPlan *plan, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_handoff_rewrite_mpost(SiftScopeWrite *out, const SiftScopeMeta *old, const SiftScopeHandoffPlan *plan, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_handoff_build_object(const SiftScopeMeta *old, const SiftScopeHandoffPlan *plan, const SiftPartDesc *summary, SiftScopeWrite *sw, SiftScopeMetaHeader *new_hdr_out, bool *need_rewrite_out, SiftErrBuf *err);

extern bool sift_f2b_hook_lineage_map_holds(const SiftLineageEvent *ev, const SiftLineageGranMap *gm, const SiftScopeAbsorbed *absorbed, uint64 read_bloom);
extern SiftStatus sift_f2b_hook_lineage_plan_init(const SiftScopeMeta *old, const SiftLineageLog *log, void *ab_buf, uint64 *mg, uint32 *nev, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_lineage_aff_read_runs(const SiftScopeMeta *old, SiftHandoffAffPart *aff, uint32 a, ScopeGenerationRunV3 *runs, uint32 *rcnt, uint32 *loff, SiftErrBuf *err);
extern void sift_f2b_hook_lineage_aff_set_off(SiftHandoffAffPart *aff, uint32 a, uint32 loff);
extern void sift_f2b_hook_lineage_ev_info(const SiftLineageLog *log, uint32 e, const SiftLineageEvent **evp, uint32 *fl, uint64 *pid, uint32 *nm, const SiftLineageGranMap **gm);
extern bool sift_f2b_hook_gen_map_find(const SiftGenMap *gm, uint64 key, uint32 *val);
extern bool sift_f2b_hook_u64set_has(const SiftU64Set *set, uint64 key);
extern int64 sift_f2b_hook_cdict_find(SiftCDict *seen, const char *s, uint32 len);
extern SiftStatus sift_f2b_hook_cdict_intern(SiftCDict *seen, const char *s, uint32 len, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_dim_repalloc(void *old_ptr, Size bytes, void **out_ptr, SiftErrBuf *err);
extern bool sift_f2b_hook_dims_cfg_explicit(const SiftF2ScopeCfg *cfg);
extern SiftStatus sift_f2b_hook_dims_flag_invariant(SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_dim_plan_write_fs(FileSet *fs, const char *name, const SiftScopeDimPlan *plan, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_dim_plan_read_fs(FileSet *fs, const char *name, uint32 n, Size dbytes, SiftScopeDimPlan *plan, SiftErrBuf *err);
extern void sift_f2b_hook_dims_finalize_apply(SiftF2ScopeCfg *cfg, SiftScopeBuildSpec *spec, const SiftDimCand *cands, uint32 ncands, const uint8 (*rollups)[2], uint32 nrollups);
extern SiftStatus sift_f2b_hook_dims_from_p1_run(const SiftF2Store *store, const struct SiftBuildSharedCodecs *codecs, SiftF2ScopeCfg *cfg, int32 excl_leaf, SiftScopeBuildSpec *spec, SiftScopeDimPlan *plan, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_dims_hold_run(SiftF2ScopeParts *p, const SiftF2ScopeCfg *cfg, const SiftScopeBuildSpec *spec, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_dims_layout_run(const SiftF2Store *store, const SiftScopeMeta *meta, SiftF2ScopeLayout *out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_scope_write_pad(SiftScopeWrite *out, SiftErrBuf *err);
extern void sift_f2b_hook_handoff_plan_swaps(const SiftScopeHandoffPlan *p, const SiftScopeGenSwap **sw, uint32 *n, uint64 *mg);
extern SiftStatus sift_f2b_hook_ent_route_invariant(const char *msg, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_ent_route_rewrite_hdr(SiftScopeWrite *out, const SiftScopeSection *old_sec, uint64 nmg, uint64 *bl, bool *hp, uint64 *hs, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_handoff_rewrite_mpost_run(SiftScopeWrite *out, const SiftScopeMeta *old, const SiftScopeHandoffPlan *plan, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_handoff_build_object_run(const SiftScopeMeta *old, const SiftScopeHandoffPlan *plan, const SiftPartDesc *summary, SiftScopeWrite *sw, SiftScopeMetaHeader *nh_out, bool *nr_out, SiftErrBuf *err);

/* Wave 4B part 2 ABI asserts + entrypoints + hooks */
#include "col/f2/build/par.h"
#include "col/f2/scope/build_fused_int.h"
#include "col/f2/scope/probe.h"
StaticAssertDecl(sizeof(SiftPartGidxMap) == 12, "SiftPartGidxMap Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopePartMapEntry) == 16, "SiftScopePartMapEntry Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeMergeSrc) == 32, "SiftScopeMergeSrc Rust ABI parity");

extern SiftStatus sift_rs_f2b_object_pairs(SiftF2ScopeParts *p, SiftScopePairMap **pm_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_key_map(Relation heap, Relation index, const SiftScopeSpec *spec, bool write, SiftKeyMap **km_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_pair_attach(const SiftPairRef *pref, const void *page, SiftScopePairMap *pm_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_pair_share(const SiftScopePairMap *pm, void *page, SiftPairRef *ref_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_pair_pages(SiftScopeSpool *pairs, SiftScopeSpool *keys, bool multiset, SiftScopePairMap **pm_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_build_pairs(Relation heap, Relation index, const SiftF2ScopeCfg *sc, Snapshot snap, SiftKeyMap *km, SiftScopePairMap **pm_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_fuse_parts_gen_map(const SiftScopePartMapEntry *parts, uint32 nparts, SiftGenMap *gm, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_fuse_build_part_map(const SiftScopeMeta *m, const SiftScopePartMapEntry *parts, uint32 nparts, const SiftGenMap *gm, SiftScopeMergeSrc *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_fuse_srcs_open(const FuseHdr *h, int32 s, FileSet *fs, BufFile *const *local, const SiftScopePartMapEntry *parts, uint32 nparts, const SiftGenMap *gm, FuseParSrcs *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_fuse_srcs_close(FuseParSrcs *srcs, void (*close_file)(BufFile *volatile *), SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_fuse_par_leader(SiftF2ScopeFuse *fz, SharedFileSet *sfs, dsa_area *dsa, const SiftF2BuildRange *ranges, const SiftF2BuildRangeOut *range_out, int32 nranges, bool concurrent, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_fuse_par_worker(void *fuse_shm, SharedFileSet *sfs, dsa_area *dsa, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_fuse_par_cleanup(void *fuse_shm, dsa_area *dsa, SiftErrBuf *err);

extern SiftStatus sift_f2b_hook_object_pairs_run(SiftF2ScopeParts *p, SiftScopePairMap **pm_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_key_map_run(Relation heap, Relation index, const SiftScopeSpec *spec, bool write, SiftKeyMap **km_out, SiftErrBuf *err);
extern Size sift_f2b_hook_pair_bytes(const SiftScopePairMap *pm);
extern SiftStatus sift_f2b_hook_pair_attach_run(const SiftPairRef *ref, const void *page, SiftScopePairMap *out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_pair_share_run(const SiftScopePairMap *pm, void *page, SiftPairRef *out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_pair_pages_run(SiftScopeSpool *pairs, SiftScopeSpool *keys, bool multiset, SiftScopePairMap **out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_build_pairs_run(Relation heap, Relation ix, const SiftF2ScopeCfg *sc, Snapshot snap, SiftKeyMap *km, SiftScopePairMap **out, SiftErrBuf *err);
#ifdef SIFT_TESTING
extern void sift_f2b_hook_pair_fold_run(const SiftScopePairMap *pm, bool begin);
#endif
extern SiftStatus sift_f2b_hook_gen_map_init_put(SiftGenMap *gm, const SiftScopePartMapEntry *pts, uint32 n, SiftErrBuf *err);
extern void sift_f2b_hook_meta_nparts_part_at(const SiftScopeMeta *m, uint32 *np);
extern SiftStatus sift_f2b_hook_meta_part_at(const SiftScopeMeta *m, uint32 j, SiftScopePartMapEntry *e, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_fuse_part_missing_inv(uint64 pg, uint32 ng, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_fuse_srcs_open_run(const FuseHdr *h, int32 s, FileSet *fs, BufFile *const *local, const SiftScopePartMapEntry *parts, uint32 nparts, const SiftGenMap *gm, FuseParSrcs *out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_fuse_srcs_close_run(FuseParSrcs *srcs, void (*close_file)(BufFile *volatile *), SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_fuse_par_leader_run(SiftF2ScopeFuse *fz, SharedFileSet *sfs, dsa_area *dsa, const SiftF2BuildRange *ranges, const SiftF2BuildRangeOut *rout, int32 nranges, bool conc, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_fuse_par_worker_run(void *shm, SharedFileSet *sfs, dsa_area *dsa, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_fuse_par_cleanup_run(void *shm, dsa_area *dsa, SiftErrBuf *err);

#endif /* SIFT_F2_SCOPE_F2B_HOOKS2_INT_H */
