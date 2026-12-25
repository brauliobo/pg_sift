/*
 * col/f2/scope/f2b_hooks_int.h - Shared prototypes and compile-time ABI
 * assertions for the thin SIFT_HOST_TRY / SIFT_RS_CALL hook shims backing
 * rust/crates/sift-ffi/src/f2b_scope_ffi/.
 */
#ifndef SIFT_F2_SCOPE_F2B_HOOKS_INT_H
#define SIFT_F2_SCOPE_F2B_HOOKS_INT_H

#include "postgres.h"

#include "access/parallel.h"
#include "access/xact.h"
#include "access/xlog.h"
#include "fmgr.h"
#include "lib/stringinfo.h"
#include "miscadmin.h"
#include "postmaster/autovacuum.h"
#include "postmaster/bgworker.h"
#include "storage/lmgr.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"

#include "col/compress.h"
#include "col/f2/cache.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/access.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/mask.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/cube/opt_stream.h"
#include "col/f2/cube/pair_ckpt.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/chunk_cow.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/scope/delta_journal.h"
#include "col/f2/scope/impact.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/lineage.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/members.h"
#include "col/f2/scope/plan_synopsis.h"
#include "col/f2/scope/scope.h"
#include "col/f2/scope/xstats.h"
#include "col/f2/store/store.h"
#include "core/bounds.h"
#include "core/catalog.h"
#include "core/cmp.h"
#include "core/dispatch.h"
#include "core/explain.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/meta.h"
#include "core/horizon.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "core/page_io.h"
#include "core/u64set.h"
#include "core/worker.h"
#include "host_pg/ffi_pg.h"

StaticAssertDecl(sizeof(RelFileLocator) == 12, "RelFileLocator Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeSection) == 40, "SiftScopeSection Rust ABI parity");
StaticAssertDecl(sizeof(ScopePlaneSpan) == 12, "ScopePlaneSpan Rust ABI parity");
StaticAssertDecl(sizeof(ScopeEmSpan) == 40, "ScopeEmSpan Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeEntityMonthEntry) == 32, "SiftScopeEntityMonthEntry Rust ABI parity");
StaticAssertDecl(sizeof(ScopeDeltaJournalHdr) == 64, "ScopeDeltaJournalHdr Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopePlanSynopsisHdr) == 496, "SiftScopePlanSynopsisHdr Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopePlanSynopsisKey) == 24, "SiftScopePlanSynopsisKey Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopePlanSynopsis) == 2032, "SiftScopePlanSynopsis Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeExecStats) == 360, "SiftScopeExecStats Rust ABI parity");
StaticAssertDecl(sizeof(SiftDeltaStats) == 128, "SiftDeltaStats Rust ABI parity");
StaticAssertDecl(sizeof(ScopeKeyLayout) == 48, "ScopeKeyLayout Rust ABI parity");
StaticAssertDecl(sizeof(ScopeStreamSeg) == 32, "ScopeStreamSeg Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopePck2Cursor) == 216, "SiftScopePck2Cursor Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeMultiKeyList) == 40, "SiftScopeMultiKeyList Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeReadMask) == 24, "SiftScopeReadMask Rust ABI parity");
StaticAssertDecl(sizeof(SiftBridgeUnnamed) == 328, "SiftBridgeUnnamed Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeImpactPlan) == 56, "SiftScopeImpactPlan Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeDirty) == 40, "SiftScopeDirty Rust ABI parity");
StaticAssertDecl(sizeof(SiftF2MemberRead) == 192, "SiftF2MemberRead Rust ABI parity");
StaticAssertDecl(sizeof(SiftF2MemberRow) == 16, "SiftF2MemberRow Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeMembers) == 24, "SiftScopeMembers Rust ABI parity");

typedef struct CPlanSynopsisKeyRow
{
	int64		scope_key;
	uint64		row_count;
	uint32		granule_count;
	uint32		member_count;
	int64		time_min;
	int64		time_max;
} CPlanSynopsisKeyRow;

typedef struct CPlanSynopsisBuildRaw
{
	bool		eligible;
	bool		ready;
	bool		has_root;
	bool		has_entity_month;
	bool		has_em_day_masks;
	bool		has_dsets;
	bool		has_map_meas;
	bool		has_list_meas;
	bool		has_list_cube;
	bool		has_base_bins;
	bool		base_bins_ok;
	bool		clustered;
	bool		layout_ok;
	uint8		njournals;
	uint8		nrings;
	bool		multi_topk;
	uint8		ndims;
	uint8		nrollups;
	uint16		topk;
	int16		time_leaf;
	int16		ring_leaf[3];
	int16		dim_leaf[SIFT_SCOPE_LAYOUT_DIMS];
	uint8		dim_kind[SIFT_SCOPE_LAYOUT_DIMS];
	SiftScopeLayoutRollup rollups[SIFT_SCOPE_LAYOUT_ROLLUPS];
	uint32		base_bin_meas;
	double		base_bin_cut[SIFT_SCOPE_SYNOPSIS_MAX_BASE_BINS][2];
	SiftDerivedLinkHeader link_hdr;
	uint64		covered_base_rows;
	uint64		summary_gen;
	uint64		schema_hash;
	uint64		total_granules;
	SiftScopeStampImage stamps[3];
	uint32		nkeys;
	CPlanSynopsisKeyRow *keys_ptr;
} CPlanSynopsisBuildRaw;

typedef struct CParBgPolicyEnv
{
	bool		standalone;
	bool		blocked;
	bool		paced;
	int32		max_parallel_maint;
	int32		max_parallel;
	int32		rel_pw;
	bool		maint_async_enabled;
	int32		diag_configured_max;
	int32		diag_effective_max;
} CParBgPolicyEnv;

/* Wave 1A Rust FFI entrypoints */
extern SiftStatus sift_rs_f2b_plane_spans(const SiftScopeSection *obj, ScopePlaneSpan *spans, int *count_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_em_pack(const SiftScopeSection *raw, uint64 start, uint64 len, uint64 section_len,
									  uint64 pair_data, ScopeChunkReader *old_ctree, SiftScopeWrite *out,
									  uint64 *bytes_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_align_chunk_out(SiftScopeWrite *out, uint32 len, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_chunk_stream_range(uint64 off, uint32 len,
												 void (*read_fn)(const void *, uint64, uint32, char *), const void *src,
												 void (*sink_fn)(void *, const char *, uint32), void *dst, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_copy_reused_chunk(SiftScopeWrite *out, ScopeChunkReader *old, uint64 old_off,
												uint32 old_len, bool align_page, uint64 *off_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_ctree_verify(Relation rel, const SiftPart *part, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_plan_synopsis_build(Relation index, const SiftDerivedLedger *ledger,
												  SiftScopePlanSynopsis *out, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_plan_synopsis_apply(Page page, const SiftScopePlanSynopsis *syn, bool has_syn, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_plan_synopsis_read_meta(Relation index, SiftScopePlanSynopsis *syn_out, bool *has_syn_out,
													  SiftColMetaPageData *meta_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_plan_synopsis_fill_layout(Relation rel, Relation owner, const SiftF2Store *store,
														int time_leaf, SiftF2ScopeLayout *dims_layout,
														bool *has_base_bins, SiftScopeBaseBins *base_bins,
														uint64 *summary_gen, int *topk, Bitmapset **rings,
														bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_dj_read_hdr(Relation rel, const SiftPart *part, ScopeDeltaJournalHdr *out, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_dj_open(Relation rel, const SiftPart *part, SiftScopeMeta *m, uint32 flags, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_dj_verify(Relation rel, const SiftPart *part, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_dj_write(const SiftScopeStorage *storage, int ord, const SiftScopeMeta *old,
									   const char *raw, uint32 raw_len, uint32 nkeys, uint64 gen, uint32 total_nkeys,
									   SiftManifestScopeRef *ref_out, SiftPartDesc *summary, uint64 started,
									   bool *wrote_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_unnamed_written(Relation rel, SiftErrBuf *err);
extern void sift_rs_f2b_unnamed_xact_end(bool is_abort);
extern void sift_rs_f2b_unnamed_subxact_end(bool is_abort_sub, bool is_commit_sub, SubTransactionId my_subid, SubTransactionId parent_subid);
extern void sift_rs_f2b_xs_add(SiftScopeExecStats *into, const SiftScopeExecStats *x);
extern SiftStatus sift_rs_f2b_xs_explain(const SiftScopeExecStats *x, ExplainState *es, SiftErrBuf *err);

/* Wave 2A Rust FFI entrypoints */
extern SiftStatus sift_rs_f2b_read_footer_meta(const SiftScopeSection *obj, const SiftScopeSecEntry *e, uint32 rec_size,
											   uint32 *nrec, uint64 *recs_off, uint64 *pool_len, bool *off64,
											   bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_partition_stream_ex(const ScopeKeyLayout *kl, const SiftScopeSecEntry *dir, uint32 nsec,
												  uint64 stream_start, uint64 stream_end, uint16 target, uint64 max_raw,
												  bool stable, bool split_footers, ScopeStreamSeg *segs,
												  uint16 *nsegs_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_preserve_stream(const SiftScopeSection *obj, const ScopeChunkReader *old, bool hot,
											  ScopeStreamSeg *segs, uint16 nsegs, uint16 *nsegs_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_chunk_key_bound(const ScopeKeyLayout *kl, int64 key, bool upper, uint32 *bound_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_pck2_cursor_open(SiftScopePck2Cursor *c, const SiftScopeSection *s, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_pck2_cursor_lookup(SiftScopePck2Cursor *c, int64 member, int64 *keys, uint32 max,
												 uint32 *count_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_route_members_keys(const SiftScopeMeta *m, const int64 *members, uint32 nmembers,
												 int64 **keys, uint32 *nkeys, SiftScopeMultiKeyList *multi,
												 int64 **keyless, uint32 *nkeyless, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_member_mask_multi(const SiftScopeMeta *m, const int64 *keys, uint32 nkeys,
												const SiftScopeMultiKeyList *multi, SiftScopeReadMask *mask, SiftErrBuf *err);
extern void sift_rs_f2b_bridge_xact_end(void);
extern void sift_rs_f2b_bridge_subxact_end(bool is_abort, bool is_commit, SubTransactionId my_subid, SubTransactionId parent_subid);
extern void sift_rs_f2b_bridge_unlink(const void *owner);
extern SiftStatus sift_rs_f2b_bridge_pin(const void *owner, MemoryContext cx, Relation rel, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_bridge_mark_replacements(const void *owner, MemoryContext cx, const uint64 *new_gens, uint32 nnew, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_bridge_mark_unnamed(const void *owner, MemoryContext cx, const void *desc, uint64 part_gen, uint64 part_id, const void *dead, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_am_plan_impact(Relation heap, Relation base, Relation index,
											 const SiftDerivedLedger *ledger, const SiftPlanSnapshot *plan,
											 SiftScopeImpactPlan *out, bool *ok_out, SiftErrBuf *err);
extern int64 sift_rs_f2b_member_probes_get(bool reset);
extern SiftStatus sift_rs_f2b_member_add(SiftF2MemberRead *r, int64 member, const int64 *key, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_member_finish(SiftF2MemberRead *r, Oid member_type, uint32 groups, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_key_members(Relation heap, Relation index, Relation summary, int ord, Snapshot snap,
										  SiftKeyMap *km, const int64 *keys, uint32 nkeys, Oid member_type,
										  bool by_key, SiftScopeMembers *out, SiftErrBuf *err);

/* Hook prototypes */
extern SiftStatus sift_f2b_hook_chunk_raw_read(const SiftScopeSection *obj, uint64 off, uint64 len, void *dst, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_bytes_read(const SiftScopeSection *obj, uint64 off, uint64 len, void *dst, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_bytes_view(const SiftScopeSection *s, uint64 off, uint64 len, char **owned_out, const char **view_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_scope_write(SiftScopeWrite *out, const void *data, uint64 len, SiftErrBuf *err);
extern void sift_f2b_hook_write_meta(const SiftScopeWrite *out, uint64 *len_out, bool *has_mark, bool *has_mark_reused, bool *reference_reused);
extern void sift_f2b_hook_write_add_len(SiftScopeWrite *out, uint64 delta);
extern SiftStatus sift_f2b_hook_write_mark(SiftScopeWrite *out, uint64 off, uint64 len, uint16 tag, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_write_mark_reused(SiftScopeWrite *out, uint64 old_off, uint64 len, uint16 tag, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_ctree_packed_read(ScopeChunkReader *r, uint64 off, uint64 len, void *dst, SiftErrBuf *err);
extern bool sift_f2b_hook_ctree_has_cow(const ScopeChunkReader *r);
extern void sift_f2b_hook_ctree_em_info(const ScopeChunkReader *r, uint64 *em_start, uint64 *em_off, const ScopeEmSpan **spans_out, uint32 *nspans_out);
extern SiftStatus sift_f2b_hook_cow_has_range(const ScopeChunkReader *r, uint64 off, uint64 len, uint16 tag, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_scpool_find_source(const SiftScopeSection *raw, uint64 off, uint64 len, const ScopeChunkReader *old, uint64 *src_off_out, bool *found_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_scpool_same_source(const SiftScopeSection *raw, uint64 off, uint64 len, const ScopeChunkReader *old, uint64 old_off, bool *same_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_pack_subs_emit(const SiftScopeSection *src, uint64 src_off, uint32 len, int level, SiftScopeWrite *out, uint16 tag, uint32 *packed_len_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_stream_range_cb(uint64 off, uint32 len, void (*read_fn)(const void *, uint64, uint32, char *), const void *src, void (*sink_fn)(void *, const char *, uint32), void *dst, char *buf, SiftErrBuf *err);
extern void sift_f2b_hook_chunk_stats_add(uint32 kind, uint64 val);
extern SiftStatus sift_f2b_hook_ctree_verify_part(Relation rel, const SiftPart *part, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_syn_collect(Relation index, const SiftDerivedLedger *ledger, CPlanSynopsisBuildRaw *raw_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_syn_apply(Page page, const SiftScopePlanSynopsis *syn, Size syn_bytes, bool has_syn, Size crc_off, Size crc_from, SiftErrBuf *err);
extern bool sift_f2b_hook_syn_page_meta_ok(const Page page);
extern bool sift_f2b_hook_syn_tail_check(const SiftColMetaPageData *meta, const void *tail, Size tail_len, Size hdr_size, SiftScopePlanSynopsisHdr *hdr_out);
extern bool sift_f2b_hook_syn_links_match(const SiftColMetaPageData *meta, uint64 link_gen, BlockNumber link_blk, uint32 nlinks);
extern bool sift_f2b_hook_syn_crc_ok(const void *tail, Size tail_len, Size crc_from, uint32 crc);
extern SiftStatus sift_f2b_hook_syn_read_meta(Relation index, SiftScopePlanSynopsis *raw_syn, Size *tlen_out, SiftColMetaPageData *meta_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_syn_fill_layout_apply(Relation rel, Relation owner, const SiftF2Store *store, int time_leaf, const SiftScopePlanSynopsis *syn, SiftF2ScopeLayout *dims_layout, bool *has_base_bins, SiftScopeBaseBins *base_bins, uint64 *summary_gen, int *topk, Bitmapset **rings, bool *ok_out, SiftErrBuf *err);
extern void sift_f2b_hook_dj_sec_info(const SiftPart *part, uint64 *sec_len_out, bool *has_sec_out);
extern SiftStatus sift_f2b_hook_dj_read_sec(Relation rel, const SiftPart *part, uint64 off, uint64 len, void *dst, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_dj_require_codec(int alg, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_dj_open_attach(Relation rel, const ScopeDeltaJournalHdr *hdr, char *raw, SiftScopeMeta *m, uint32 flags, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_dj_verify_finish(Relation rel, const SiftPart *part, const ScopeDeltaJournalHdr *hdr, char *raw, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_dj_corrupt(Relation rel, const SiftPart *part, const char *msg, SiftErrBuf *err);
extern void sift_f2b_hook_dj_write_base_info(const SiftScopeMeta *old, uint64 *base_gen, BlockNumber *base_blk, uint32 *base_nbytes, bool *ok_out);
extern SiftStatus sift_f2b_hook_dj_write_commit(const SiftScopeStorage *storage, int ord, const char *buf, uint64 sec_len, uint64 gen, uint32 total_nkeys, SiftManifestScopeRef *ref_out, SiftPartDesc *summary, uint64 started, SiftErrBuf *err);
extern void sift_f2b_hook_unnamed_register(void);
extern void sift_f2b_hook_unnamed_xact_touch(void);
extern void sift_f2b_hook_unnamed_note_orphans(const RelFileLocator *loc);
extern void sift_f2b_hook_unnamed_rel_info(Relation rel, RelFileLocator *loc_out, SubTransactionId *subid_out);
extern SiftStatus sift_f2b_hook_unnamed_invariant(int count, SiftErrBuf *err);
extern void sift_f2b_hook_delta_stats_merge(SiftDeltaStats *into, const SiftDeltaStats *x);
extern void sift_f2b_hook_xs_explain_info(ExplainState *es, bool *details_out, bool *is_text_out);
extern SiftStatus sift_f2b_hook_xs_prop_u64(ExplainState *es, const char *name, uint64 val, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_xs_prop_text(ExplainState *es, const char *name, const char *val, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_xs_group(ExplainState *es, const char *name, bool open, SiftErrBuf *err);
extern void sift_f2b_hook_par_bg_env(const SiftScopeStorage *storage, Relation heap, CParBgPolicyEnv *out);
extern bool sift_f2b_hook_par_maint_ok(const SiftScopeStorage *storage, Relation heap);
extern bool sift_f2b_hook_preserve_check(const SiftScopeSection *obj, const ScopeChunkReader *old, bool hot);
extern SiftStatus sift_f2b_hook_chunk_next_reusable(const SiftScopeSection *obj, const ScopeChunkReader *old, bool hot, uint32 *ref_i, uint16 *chunk_k, const bool *selected, uint64 cursor, uint64 end_limit, uint16 *k_out, uint64 *len_out, uint64 *dst_out, uint32 *key_first_out, uint32 *key_count_out, bool *found_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_pck2_read_hdr(const SiftScopeSection *s, SiftPairCkptV2Hdr *h_out, bool *ok_out, SiftErrBuf *err);
extern void sift_f2b_hook_meta_route_secs(const SiftScopeMeta *m, const SiftScopeSection **member_keys_out, const SiftScopeSection **pair_ckpt_v2_out);
extern SiftStatus sift_f2b_hook_rmask_member_one(const SiftScopeMeta *m, int64 key, SiftScopeReadMask *mask_out, SiftErrBuf *err);
extern void sift_f2b_hook_bridge_register_cbs(void);
extern SiftStatus sift_f2b_hook_bridge_register_mcxt(MemoryContext cx, const void *owner, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_bridge_pin_rel(Relation rel, uint64 *lock_rel_out, SubTransactionId *subxid_out, SiftErrBuf *err);
extern void sift_f2b_hook_bridge_unpin_lockrel(uint64 lock_rel);
extern void sift_f2b_hook_meta_probe_step(void);
extern void sift_f2b_hook_ocr_key_chunks(const ScopeChunkReader *ocr, uint16 *nchunks_out, uint16 *nkey_chunks_out, const uint16 **key_chunks_out, const int64 **max_hi_out, const ScopeKeyRangeChunk **chunks_out);
extern SiftStatus sift_f2b_hook_impact_plan_run(Relation heap, Relation base, Relation index, const SiftDerivedLedger *ledger, const SiftPlanSnapshot *plan, SiftScopeImpactPlan *out, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_spool_write_row(SiftSpool *spool, const SiftF2MemberRow *row, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_spool_rewind(SiftSpool *spool, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_spool_read_row(SiftSpool *spool, SiftF2MemberRow *row, SiftErrBuf *err);
extern bool sift_f2b_hook_mem_would_exceed(SiftMemTracker *mem, Size bytes);
extern SiftStatus sift_f2b_hook_scope_key_datum(Oid typ, SiftKeyMap *map, int64 id, Datum *datum_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_key_members_exec(Relation heap, Relation index, Relation summary, int ord, Snapshot snap, SiftKeyMap *km, const int64 *keys, uint32 nkeys, Oid member_type, bool by_key, SiftScopeMembers *out, SiftErrBuf *err);

/* Batch 2B ABI asserts + entrypoints + hooks */
StaticAssertDecl(sizeof(ScopeOptSubEntry) == 32, "ScopeOptSubEntry Rust ABI parity");
StaticAssertDecl(sizeof(ScopeCowSpan) == 56, "ScopeCowSpan Rust ABI parity");
StaticAssertDecl(sizeof(ScopeCowDir) == 16, "ScopeCowDir Rust ABI parity");
StaticAssertDecl(sizeof(ScopeHotSubKey) == 32, "ScopeHotSubKey Rust ABI parity");
StaticAssertDecl(sizeof(SiftManifestScopeRef) == 16, "SiftManifestScopeRef Rust ABI parity");

extern SiftStatus sift_rs_f2b_lz4_pack(const char *raw, uint64 len, StringInfo out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_opt_prepare_sub(SiftScopeWrite *out, uint64 base_off, ScopeOptSubEntry *ent, const SiftScopeSection *raw_obj, uint64 raw_off, char **raw_buf, Size *raw_cap, uint32 *crc_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_opt_read_old_ents(ScopeChunkReader *old_ctree, uint64 old_blob_off, uint64 old_blob_len, uint32 *old_cnt_out, ScopeOptSubEntry **ents_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_opt_compress_sub(SiftScopeWrite *out, ScopeOptSubEntry *ent, const char *raw_buf, uint32 rlen, int level, char **comp_buf, Size *comp_cap, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_fill_chunk_keys(const SiftScopeSection *raw_obj, const ScopeKeyLayout *kl, const ScopeChunkReader *old_ctree, bool stable_cow, bool direct, const ScopeStreamSeg *hot_segs, uint16 nhot_segs, const ScopeStreamSeg *cold_segs, uint16 ncold_segs, ScopeKeyRangeChunk *chunks, uint16 nchunks, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_pack_route_subs(const SiftScopeSection *raw_obj, const SiftScopeSecEntry *dir, uint32 nsec, uint64 route_start, uint64 route_raw_len, int level, SiftScopeWrite *out, ScopeChunkReader *old_ctree, uint64 *out_off, uint64 *bytes_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_pack_opt_dir(const SiftScopeSection *raw_obj, uint64 start, uint64 raw_len, SiftScopeWrite *out, ScopeChunkReader *old_ctree, uint64 *new_blob_off, uint64 *bytes_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_cow_encode(const ScopeCowDir *dir, uint64 *len_out, void **ptr_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_cow_open(Relation rel, const SiftPart *root, const SiftSecDirEntry *data_sec, const ScopeCowDir **dir_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_cow_copy_spans(const ScopeCowDir *prior, uint64 old_off, uint64 len, uint16 tag, uint64 new_off, ScopeCowSpan **spans_p, uint64 **borrowed_p, uint32 *nspans_p, uint32 *cap_p, uint64 *borrowed_total, MemoryContext mcxt, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_cow_read(ScopeChunkReader *r, uint64 off, uint64 len, void *dst, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_cow_plan(Relation rel, const SiftScopeWrite *packed, ScopeChunkReader *old, const ScopeCowSpan *spans, int nspans, SiftScopeWrite *local, uint64 *cost_out, ScopeCowDir **dir_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_cow_write(Relation rel, struct SiftDerivedBuild *build, const SiftScopeWrite *packed, ScopeCowDir *dir, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_cow_needs_repack(Relation rel, const SiftPartDesc *root, bool *need_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_cow_dead_bytes(Relation rel, const SiftPartDesc *root, uint64 *dead_out, uint64 *total_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_cow_repack(Relation rel, struct SiftDerivedBuild *build, SiftPartDesc *root, uint64 publication_cost, uint64 started, bool *done_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_cow_link(Relation rel, const SiftPartDesc *root, const SiftPartDesc *staging, struct SiftDerivedBuild *build, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_scope_file_seek(BufFile *file, uint64 off, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_scope_file_read(BufFile *file, uint64 off, uint64 len, char *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_scope_pack(const StringInfoData *obj, StringInfo out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_scope_open_part(Relation rel, const SiftPart *part, SiftScopeMeta *m, uint32 flags, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_scope_open_ref(Relation rel, const SiftManifestScopeRef *sref, SiftScopeMeta *m, uint32 flags, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_ctree_open(Relation rel, const SiftPart *part, SiftScopeMeta *m, uint32 flags, bool *ok_out, SiftErrBuf *err);

extern SiftStatus sift_f2b_hook_stringinfo_init_set(StringInfo si, const char *data, int len, SiftErrBuf *err);
extern void sift_f2b_hook_pool_refs(const SiftScopeSection *obj, const void **refs_out, uint32 *nrefs_out);
extern void sift_f2b_hook_ctree_reuse_meta(const ScopeChunkReader *old, bool hot, const uint64 **start_out, uint16 *nchunks_out, uint64 *base_out, const ScopeKeyRangeChunk **chunks_out, const ScopeCowDir **cow_out);
extern void sift_f2b_hook_ctree_route_opt_info(const ScopeChunkReader *old, uint64 *route_start_out, uint64 *res0_out, uint64 *res1_out, uint64 *opt_blob_off_out, uint64 *opt_blob_len_out);
extern SiftStatus sift_f2b_hook_opt_copy_old_sub(ScopeChunkReader *old_ctree, SiftScopeWrite *out, ScopeOptSubEntry *ent, const ScopeOptSubEntry *old_ent, uint64 old_blob_off, uint64 old_blob_len, char **comp_buf, Size *comp_cap, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cow_open_raw(Relation rel, const SiftPart *root, const SiftSecDirEntry *data_sec, uint64 *root_gen_out, BlockNumber *root_blk_out, uint64 *data_len_out, uint64 *sec_len_out, char **raw_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cow_seg_corrupt(Relation rel, uint64 part_gen, const char *msg, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cow_reader_read(ScopeChunkReader *r, uint64 off, uint64 len, void *dst, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cow_plan_read_packed(const SiftScopeWrite *packed, uint64 off, uint64 len, char *dst, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cow_same_payload(ScopeChunkReader *old, const ScopeCowSpan *span, const SiftScopeWrite *packed, uint64 packed_off, bool *same_out, SiftErrBuf *err);
extern uint64 sift_f2b_hook_cow_batch_cost(Relation rel, uint64 len);
extern SiftStatus sift_f2b_hook_cow_flush_batch(Relation rel, struct SiftDerivedBuild *build, const SiftScopeWrite *packed, const ScopeCowDir *src_dir, SiftPart **parts_cache, ScopeCowDir *dir, uint16 tag, const uint32 *idxs, uint32 nb, uint64 len, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cow_repack_run(Relation rel, struct SiftDerivedBuild *build, SiftPartDesc *root, uint64 publication_cost, uint64 started, bool *done_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cow_link_run(Relation rel, const SiftPartDesc *root, const SiftPartDesc *staging, struct SiftDerivedBuild *build, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_cow_root_open_dir(Relation rel, const SiftPartDesc *root, const ScopeCowDir **dir_out, MemoryContext *cx_out, MemoryContext *prev_out, SiftErrBuf *err);
extern void sift_f2b_hook_cow_root_close_cx(MemoryContext cx, MemoryContext prev);
extern void sift_f2b_hook_cow_stats_add(uint32 kind);
extern const ScopeCowDir *sift_f2b_hook_ctree_cow_ptr(const ScopeChunkReader *old);
extern void sift_f2b_hook_plan_scopes(const SiftPlanSnapshot *plan, const SiftManifestScopeRef **scopes_out, int *nscopes_out);
extern SiftStatus sift_f2b_hook_scope_pack_flat(const StringInfoData *obj, StringInfo out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_scope_open_part_run(Relation rel, const SiftPart *part, SiftScopeMeta *m, uint32 flags, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_scope_open_ref_run(Relation rel, const SiftManifestScopeRef *sref, SiftScopeMeta *m, uint32 flags, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_ctree_open_run(Relation rel, const SiftPart *part, SiftScopeMeta *m, uint32 flags, bool *ok_out, SiftErrBuf *err);

/* Batch 2C ABI asserts + entrypoints + hooks (chunk_tree + chunk_pack) */
StaticAssertDecl(sizeof(ScopeChunkReader) == 31368, "ScopeChunkReader Rust ABI parity");
StaticAssertDecl(sizeof(ScopeSubLruSlot) == 32, "ScopeSubLruSlot Rust ABI parity");
StaticAssertDecl(sizeof(ScopeSubIdxWin) == 1048, "ScopeSubIdxWin Rust ABI parity");
StaticAssertDecl(sizeof(ScopeOptCache) == 4256, "ScopeOptCache Rust ABI parity");
StaticAssertDecl(sizeof(ScopeStreamChunkPlan) == 48, "ScopeStreamChunkPlan Rust ABI parity");
#ifdef SIFT_TESTING
StaticAssertDecl(sizeof(SiftScopeChunkStats) == 232, "SiftScopeChunkStats Rust ABI parity");
#endif

extern SiftStatus sift_rs_f2b_ctree_read_em_dir(ScopeChunkReader *r, uint64 packed_len, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_ctree_read(ScopeChunkReader *r, uint64 off, uint64 len, void *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_ctree_pack_impl(const SiftScopeSection *raw_obj, SiftScopeWrite *out, ScopeChunkReader *old_ctree, const bool *chunk_dirty, uint64 chunk_max_raw, bool reserve_hot_hdr, bool *ok_out, SiftErrBuf *err);

extern uint64 sift_f2b_hook_part_gen(const SiftPart *part);
extern SiftStatus sift_f2b_hook_colz_require(int alg, const char *what, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_hot_sub_copy(const ScopeHotSubKey *key, uint32 off, uint32 len, uint32 expect_total, char *dst, bool *hit_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_hot_sub_get(const ScopeHotSubKey *key, uint32 *len_out, const char **ptr_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_hot_sub_put(const ScopeHotSubKey *key, uint32 relhash, const char *bytes, uint32 len, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_pack_subs_len(const SiftScopeSection *raw_obj, uint64 start, uint32 len, const ScopePlaneSpan *spans, uint32 nspans, int level, uint64 *packed_len_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_pack_subs_to(const SiftScopeSection *raw_obj, uint64 start, uint64 len, const ScopePlaneSpan *spans, uint32 nspans, int level, SiftScopeWrite *out, uint32 *crc_out, ScopeSubIndexPatch *patch_out, uint64 *plen_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_pack_or_reuse_subs(const SiftScopeSection *raw_obj, uint64 start, uint64 raw_len, const ScopePlaneSpan *spans, uint32 nspans, int level, SiftScopeWrite *out, ScopeChunkReader *old_ctree, uint64 old_off, uint64 old_len, uint64 old_start, uint64 old_raw_len, uint64 *out_off, ScopeSubIndexPatch *patch_out, uint64 *plen_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_pack_opt_subs(const SiftScopeSection *raw_obj, uint64 raw_off, uint64 raw_len, const ScopePackedRange *opt_dir_rng, uint32 magic, int level, SiftScopeWrite *out, ScopeChunkReader *old_ctree, uint64 old_blob_off, uint64 old_blob_len, uint64 old_raw_off, uint64 old_raw_len, uint64 *new_blob_off, ScopeSubIndexPatch *patch_out, uint64 *plen_out, SiftErrBuf *err);
extern bool sift_f2b_hook_pack_par_ready(uint32 nsmall);
extern SiftStatus sift_f2b_hook_pack_small_run(const SiftScopeSection *raw_obj, SiftScopeWrite *out, ScopeStreamChunkPlan *plan, uint16 count, uint64 cold_end, const ScopePlaneSpan *spans, uint32 nspans, int level, bool is_hot, ScopeChunkReader *old_ctree, ScopeKeyRangeChunk *chunks, SiftErrBuf *err);
extern bool sift_f2b_hook_write_stopped(const SiftScopeWrite *out);
extern SiftStatus sift_f2b_hook_write_at_or_si(SiftScopeWrite *out, uint64 off, const void *data, uint64 len, SiftErrBuf *err);
extern void sift_f2b_hook_opt_stats_set(int64 dset_bytes, int64 lazy_bytes);

/* Batch 2D ABI asserts + entrypoints + hooks (pack_par, spool, lz4file, handoff) */
#include "col/f2/scope/handoff.h"
#include "col/f2/scope/lz4file.h"
#include "col/f2/scope/spool.h"
StaticAssertDecl(sizeof(SiftScopeMemberKey) == 16, "SiftScopeMemberKey Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeSpill) == 1376, "SiftScopeSpill Rust ABI parity");
StaticAssertDecl(sizeof(SiftHandoffLen) == 24, "SiftHandoffLen Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopePoolBudget) == 32, "SiftScopePoolBudget Rust ABI parity");
StaticAssertDecl(sizeof(SiftHandoffWriter) == 1456, "SiftHandoffWriter Rust ABI parity");
#ifdef SIFT_TESTING
StaticAssertDecl(sizeof(SiftHandoffReader) == 1456, "SiftHandoffReader Rust ABI parity");
#endif

extern SiftStatus sift_rs_f2b_pack_subs(const SiftScopeSection *raw_obj, uint64 start, uint64 raw_len, const ScopePlaneSpan *spans, uint32 nspans, int level, StringInfo out, uint32 *raw_crc_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_pack_subs_to(const SiftScopeSection *raw_obj, uint64 start, uint64 raw_len, const ScopePlaneSpan *spans, uint32 nspans, int level, SiftScopeWrite *out, uint32 *raw_crc_out, ScopeSubIndexPatch *patch, uint64 *plen_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_pack_small_run(const SiftScopeSection *raw_obj, SiftScopeWrite *out, ScopeStreamChunkPlan *plan, uint16 nplan, uint64 cold_end, const ScopePlaneSpan *spans, uint32 nspans, int level, bool is_hot, ScopeChunkReader *old_ctree, ScopeKeyRangeChunk *chunks, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_pack_or_reuse_subs(const SiftScopeSection *raw_obj, uint64 start, uint64 raw_len, const ScopePlaneSpan *spans, uint32 nspans, int level, SiftScopeWrite *out, ScopeChunkReader *old_ctree, uint64 old_blob_off, uint64 old_blob_len, uint64 old_raw_off, uint64 old_raw_len, uint64 *new_blob_off, ScopeSubIndexPatch *patch, uint64 *bytes_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_opt_blocks_add(ScopeOptSubEntry **arr, uint32 *cnt, uint32 *cap, uint64 off, uint64 end, uint32 max_sub, uint32 *cnt_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_opt_copy_old_sub(ScopeChunkReader *old_ctree, SiftScopeWrite *out, ScopeOptSubEntry *ent, const ScopeOptSubEntry *old_ent, uint64 old_blob_off, uint64 old_blob_len, char **comp_buf, Size *comp_cap, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_pack_opt_subs(const SiftScopeSection *raw_obj, uint64 start, uint64 raw_len, const ScopePackedRange *opt_dir, uint32 expect_magic, int level, SiftScopeWrite *out, ScopeChunkReader *old_ctree, uint64 old_blob_off, uint64 old_blob_len, uint64 old_raw_off, uint64 old_raw_len, uint64 *new_blob_off, ScopeSubIndexPatch *patch, uint64 *bytes_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_spool_new(SiftMemTracker *mem, int kind, SiftScopeSpool **spool_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_spool_put(SiftScopeSpool *s, int64 a, int64 b, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_spool_sort(SiftScopeSpool *s, SiftScopeSpool **keys_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_spool_seek(SiftScopeSpool *s, uint64 row, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_spool_next(SiftScopeSpool *s, int64 *a, int64 *b, bool *has_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_lz4w_init(SiftLz4Writer *w, BufFile *f, MemoryContext mcxt, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_lz4w_write(void *w, const void *bytes, uint64 len, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_lz4w_finish(SiftLz4Writer *w, uint64 *total_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_lz4r_open(SiftLz4Reader *r, BufFile *f, uint64 disk_len, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_lz4r_read(void *r, uint64 off, uint64 len, void *dst, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_lz4r_close(SiftLz4Reader *r, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_handoff_write(SiftHandoffWriter *w, const void *bytes, uint64 len, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_handoff_finish(SiftHandoffWriter *w, SiftHandoffLen *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_handoff_reader_open(SiftHandoffReader *r, char *shm, SiftHandoffLen len, SharedFileSet *fs, const char *name, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_handoff_read(SiftHandoffReader *r, uint64 off, uint64 len, void *dst, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_handoff_reader_close(SiftHandoffReader *r, SiftErrBuf *err);

extern int sift_f2b_hook_pack_threads(uint32 nsub);
extern Size sift_f2b_hook_pack_budget(void);
extern SiftStatus sift_f2b_hook_par_pool_run(int nthreads, void (*loop_fn)(int, void *), void (*stop_fn)(void *), void *arg, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_stringinfo_init(StringInfo si, SiftErrBuf *err);
extern void sift_f2b_hook_stringinfo_patch(StringInfo si, uint64 off, const void *data, Size len);
extern void sift_f2b_hook_mem_info(SiftMemTracker *mem, MemoryContext *root_cx_out, Size *budget_out);
extern void sift_f2b_hook_mem_used(SiftMemTracker *mem);
extern int sift_f2b_hook_mem_sort_kb(int default_kb);
extern SiftStatus sift_f2b_hook_spool_new_file(SiftMemTracker *mem, BufFile **file_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_spill_init(SiftScopeSpill *w, BufFile *f, MemoryContext mcxt, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_spill_append(SiftScopeSpill *w, const void *bytes, uint64 len, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_spill_finish_lz4(SiftScopeSpill *w, uint64 *total_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_spill_open_lz4(SiftScopeSpill *r, BufFile *f, uint64 disk_len, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_spill_read(SiftScopeSpill *r, uint64 off, uint64 len, void *dst, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_spill_free(SiftScopeSpill *w, SiftErrBuf *err);
extern void sift_f2b_hook_spill_set_prefix(SiftScopeSpill *w, const char *prefix, uint64 cap);
extern uint64 sift_f2b_hook_spill_raw_len(const SiftScopeSpill *w);
extern uint64 sift_f2b_hook_mcxt_allocated(MemoryContext cx);
extern SiftStatus sift_f2b_hook_fs_create(MemoryContext mcxt, SharedFileSet *fs, const char *name, BufFile **file_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_fs_open(SharedFileSet *fs, const char *name, BufFile **file_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_handoff_gate(int kind, SiftErrBuf *err);
extern bool sift_f2b_hook_handoff_has_offsets(const SiftScopeSpill *w);
extern void sift_f2b_hook_handoff_log_write(const char *name, const SiftScopeSpill *w);
extern void sift_f2b_hook_handoff_log_read(SiftHandoffReader *r, const char *name);
extern void sift_f2b_hook_handoff_log_consumed(const SiftHandoffReader *r);
extern void sift_f2b_hook_log_dirty_chunks(uint32 total, uint32 dirty, uint32 visits);
extern void sift_f2b_hook_log_pub_live(void);
extern void sift_f2b_hook_log_pair_sort(uint64 rows, uint32 passes, uint64 reads, uint64 writes, uint64 comparisons, bool is_members);

/* Wave 3A ABI asserts + entrypoints + hooks (hot_cache, tid_memo, over_cache, probe_cache) */
#include "col/f2/scope/hot_cache_layout.h"
#include "col/f2/tid/hash.h"
#include "core/cache_slot.h"
#include "core/cachebudget.h"
#include "utils/inval.h"
#include "utils/syscache.h"
StaticAssertDecl(sizeof(SiftScopeNeedMask) == 48, "SiftScopeNeedMask Rust ABI parity");
StaticAssertDecl(sizeof(SiftDvDeltaKey) == 136, "SiftDvDeltaKey Rust ABI parity");
StaticAssertDecl(sizeof(SiftSlabCacheKey) == 216, "SiftSlabCacheKey Rust ABI parity");
StaticAssertDecl(sizeof(SiftLiveCubeKey) == 128, "SiftLiveCubeKey Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeSpan) == 24, "SiftScopeSpan Rust ABI parity");

typedef struct CGonePartsKey
{
	RelFileLocator locator;
	RelFileLocator summary;
	uint64		version;
	uint64		gen_id;
	int32		ord;
	int32		leaf;
	SiftMeasMask path_meas;
	SiftScopeNeedMask need;
	Snapshot	snap;
} CGonePartsKey;

typedef struct CProbeEnv
{
	Oid			relid;
	Oid			ix_oid;
	RelFileLocator rel_loc;
	RelFileLocator ix_loc;
	uint32		rel_hash;
	uint32		ix_hash;
	CommandId	curcid;
	CommandId	cmd_id;
	int32		nest_level;
	SubTransactionId sub_xid;
	TransactionId top_xid;
	bool		is_mvcc;
	bool		is_serializable;
} CProbeEnv;

extern SiftStatus sift_rs_f2b_hot_sub_put(const ScopeHotSubKey *key, uint32 relhash, const char *bytes, uint32 len, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_dv_delta_put(const SiftDvDeltaKey *key, Snapshot snap, bool settled, FullTransactionId settled_after, const SiftDvDeltaEntry *val, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_slab_cache_put(const SiftSlabCacheKey *key, Snapshot snap, bool settled, FullTransactionId settled_after, const SiftSlabCacheEntry *val, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_live_cube_get(const SiftLiveCubeKey *key, Snapshot snap, FullTransactionId snap_xmin, SiftScopeCubeAcc *out, bool *is_empty, bool *found_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_live_cube_put(const SiftLiveCubeKey *key, Snapshot snap, bool settled, FullTransactionId settled_after, const SiftScopeCubeAcc *cube, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_tid_granules(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint64 *tids, uint32 n, uint32 **gran, uint32 *ngran, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_gone_cache_put(const SiftF2ScopeParts *p, int64 key, SiftScopeSpan span, const SiftScopeCubeAcc *cube, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_gone_cache_get(const SiftF2ScopeParts *p, int64 key, SiftScopeSpan span, SiftScopeCubeAcc *out, int *result_out, bool *found_out, SiftErrBuf *err);
extern void sift_rs_f2b_probe_cache_inval(uint32 hash);
extern SiftStatus sift_rs_f2b_probe_cache_get(Relation rel, Relation ix, AttrNumber a_att, AttrNumber b_att, int64 key, Snapshot snap, const int64 **vals, uint32 *n, SiftCachePin **pin, bool *hit_out, SiftErrBuf *err);

extern SiftStatus sift_f2b_hook_cache_create_cx_in_current(const char *name, MemoryContext *cx_out, SiftErrBuf *err);
extern MemoryContext sift_f2b_hook_current_mcxt(void);
extern uint32 sift_f2b_hook_dv_entry_nselected(const SiftDvDeltaEntry *val);
extern SiftStatus sift_f2b_hook_dv_delta_copy_in(const SiftDvDeltaEntry *val, MemoryContext *cx_out, SiftDvDeltaEntry **copy_out, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_slab_entry_copy_in(const SiftSlabCacheEntry *val, MemoryContext *cx_out, SiftSlabCacheEntry **copy_out, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_live_cube_copy_in(const SiftScopeCubeAcc *cube, MemoryContext *cx_out, SiftScopeCubeAcc **copy_out, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_scube_copy(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src, SiftErrBuf *err);
extern void sift_f2b_hook_tid_slot_info(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, RelFileLocator *loc_out, uint64 *part_gen_out, uint32 *ng_out);
extern SiftStatus sift_f2b_hook_tid_resolve(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const uint64 *miss, uint32 nmiss, uint64 **hits_tid_out, uint32 **hits_gran_out, uint32 *nhits_out, bool *ok_out, SiftErrBuf *err);
extern void sift_f2b_hook_gone_parts_key(const SiftF2ScopeParts *p, CGonePartsKey *out);
extern Size sift_f2b_hook_scube_bytes(const SiftScopeCubeAcc *cube);
extern SiftStatus sift_f2b_hook_scube_copy_in_cx(const SiftScopeCubeAcc *cube, MemoryContext *cx_out, SiftScopeCubeAcc **copy_out, SiftErrBuf *err);
extern void sift_f2b_hook_probe_env(Relation rel, Relation ix, Snapshot snap, CProbeEnv *out);
extern void sift_f2b_hook_probe_register_syscache(void);

/* Wave 3B ABI asserts + entrypoints + hooks */
#include "col/f2/del/pend.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/scope/map_dispatch.h"
StaticAssertDecl(sizeof(SiftMeasMask) == 16, "SiftMeasMask Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeShape) == 72, "SiftScopeShape Rust ABI parity");
StaticAssertDecl(sizeof(SiftF2sSink) == 104, "SiftF2sSink Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeNewest) == 16, "SiftScopeNewest Rust ABI parity");
StaticAssertDecl(sizeof(SiftF2ScopeAdded) == 24, "SiftF2ScopeAdded Rust ABI parity");
StaticAssertDecl(sizeof(SiftF2ScopeCell) == 32, "SiftF2ScopeCell Rust ABI parity");
StaticAssertDecl(sizeof(SiftPendDelIndex) == 64, "SiftPendDelIndex Rust ABI parity");
StaticAssertDecl(sizeof(MapDispatch) == 4096, "MapDispatch Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeMapMeasure) == 88, "SiftScopeMapMeasure Rust ABI parity");
StaticAssertDecl(sizeof(SiftMapProjection) == 56, "SiftMapProjection Rust ABI parity");
StaticAssertDecl(sizeof(SiftGranuleDict) == 40, "SiftGranuleDict Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeOwners) == 24, "SiftScopeOwners Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeQueryNeeds) == 72, "SiftScopeQueryNeeds Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeDeltaStats) == 32, "SiftScopeDeltaStats Rust ABI parity");
StaticAssertDecl(sizeof(SiftScopeCubeAcc) == 664, "SiftScopeCubeAcc Rust ABI parity");

extern SiftStatus sift_rs_f2b_rowset_index(SiftF2ScopeParts *p, struct SiftF2ScopeRowSet *a, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_sink_one(SiftScopeCubeAcc *out, const SiftF2ScopeCfg *sc, SiftF2sSink *sink_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_sink_days(const SiftF2ScopeCfg *sc, int32 d_lo, uint32 nd, SiftF2sSink *sink_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_sink_add(SiftF2sSink *k, const SiftScopeRows *r, uint32 i, int64 t, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_sink_reset(SiftF2sSink *k, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_sink_free(SiftF2sSink *k, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_rowset_run_sink(const struct SiftF2ScopeRowSet *a, uint32 run, SiftScopeSpan span, SiftF2sSink *k, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_rowset_sink(SiftF2ScopeParts *p, struct SiftF2ScopeRowSet *a, int64 scope_key, SiftScopeSpan span, SiftF2sSink *k, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_slot_pending(SiftF2ScopeParts *p, const SiftF2ScopeSlot *s, const SiftPendDelIndex *pending, const SiftPendDelIndex **out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_px_may_hit(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const SiftTidIndexEntry *tix, bool *hit_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_keys_mask(SiftF2ScopeParts *p, const SiftScopeSpan *span, const SiftScopeReadMask **out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_map_strings(SiftF2ScopeParts *p, const MapDispatch **out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_map_part_code(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftScopeMapMeasure *m, int32 key_leaf, int32 *code_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_map_accum_cells(Relation rel, const SiftPreaggPart *pp, int32 cube, uint32 dict_n, uint64 *counts, bool *inexact, bool *covered_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_granule_cells(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const SiftScopeNewest *const *rows, int32 nrows, const SiftScopeNewest *base, const int32 *leaves, int32 nleaves, SiftF2ScopeCell *cells, MemoryContext out_cx, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_scope_cells(SiftF2Scope *sc, const SiftScopeNewest *rows, int32 nrows, const int32 *leaves, int32 nleaves, SiftF2ScopeCell *cells, SiftErrBuf *err);
extern void sift_rs_f2b_dv_entry_rows(const SiftDvDeltaEntry *e, SiftScopeRows *out);
extern SiftStatus sift_rs_f2b_decode_dv_granules(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftDv *dv, SiftScopeNeedMask need, const SiftDvDeltaEntry *prefix, uint32 total, SiftDvDeltaEntry *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_slot_dirty(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, bool *dirty_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_prepare_gone(SiftF2ScopeParts *p, SiftScopeSpan span, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_prepare_exclusions(SiftF2Scope *sc, SiftScopeSpan span, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_gone_sink(SiftF2ScopeParts *p, int64 scope_key, SiftScopeSpan span, SiftF2sSink *k, int32 *what_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_gone_span_cube(SiftF2ScopeParts *p, int64 scope_key, SiftScopeSpan span, SiftScopeCubeAcc *out, int32 *what_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_gone_cube(void *arg, int64 scope_key, int32 month, SiftScopeCubeAcc *out, int32 *what_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_added_keyset(SiftF2ScopeParts *p, const SiftManifestRead *mr, const SiftF2Rel *f, SiftF2KeySet *ks, bool *empty, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_added_null_time(SiftF2Scope *sc, int64 key, bool *has_null_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_added_keys(const SiftF2Scope *sc, int64 **keys, uint32 *n_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_added_top_ring(const SiftF2Scope *sc, int64 key, int32 ring, uint32 n, int64 lo, int64 hi, SiftF2ScopeAdded **out, uint32 *count_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_added_cells(SiftF2Scope *sc, const SiftF2ScopeAdded *rows, int32 nrows, const int32 *leaves, int32 nleaves, SiftF2ScopeCell *cells, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_scope_key_cube(SiftF2Scope *sc, int64 key, const SiftScopeQueryNeeds *q, SiftScopeCubeAcc *out, bool *exact, bool *has_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_scope_window_cube(SiftF2Scope *sc, int64 key, const SiftScopeQueryNeeds *q, int64 lo, int64 hi, SiftScopeCubeAcc *out, bool *has_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_scope_range_cube(SiftF2Scope *sc, int64 key, const SiftScopeQueryNeeds *q, bool ranged, bool has_lo, bool hi_max, int64 lo, int64 hi, SiftScopeCubeAcc *out, bool *served, bool *has_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f2b_scope_added_rank(const SiftF2Scope *sc, int64 key, int32 ring, int32 missing, const SiftScopeNewest *last, bool *rank_out, SiftErrBuf *err);

extern SiftStatus sift_f2b_hook_rowset_index_prep(SiftF2ScopeParts *p, struct SiftF2ScopeRowSet *a, uint32 *nruns_out, const uint32 **run_first_out, const int64 **member_out, SiftScopePairMap **pm_out, SiftErrBuf *err);
extern void sift_f2b_hook_spm_owners(const SiftScopePairMap *pm, int64 member, SiftScopeOwners *it_out);
extern bool sift_f2b_hook_spm_next(SiftScopeOwners *it, uint32 *ord_out);
extern int64 sift_f2b_hook_spm_key_of(const SiftScopePairMap *pm, uint32 ord);
extern SiftStatus sift_f2b_hook_pairs_array(uint64 n, Size width, void **ptr_out, SiftErrBuf *err);
extern void sift_f2b_hook_rowset_set_index(struct SiftF2ScopeRowSet *a, uint32 nkeys, int64 *key_val, uint32 *key_off, uint32 *key_run);
extern void sift_f2b_hook_cfg_shape_bins(const SiftF2ScopeCfg *sc, SiftScopeShape *shape_out, const double (**bin_cut_out)[2]);
extern const SiftF2ScopeCfg *sift_f2b_hook_parts_cfg(const SiftF2ScopeParts *p);
extern SiftStatus sift_f2b_hook_scube_init(SiftScopeCubeAcc *out, const SiftScopeShape *shape, SiftErrBuf *err);
extern void sift_f2b_hook_scube_free(SiftScopeCubeAcc *cube);
extern SiftStatus sift_f2b_hook_scube_add_row(SiftScopeCubeAcc *c, const SiftScopeRows *r, uint32 i, const double (*bin_cut)[2], SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_sink_day_invariant(int64 at, uint32 nd, SiftErrBuf *err);
extern void sift_f2b_hook_rowset_run_info(const struct SiftF2ScopeRowSet *a, uint32 run, uint32 *first_out, uint32 *last_out, const int64 **time_out, const uint8 **time_null_out, const SiftScopeRows **rows_out);
extern SiftStatus sift_f2b_hook_key_runs(SiftF2ScopeParts *p, struct SiftF2ScopeRowSet *a, int64 scope_key, uint32 *nruns_out, uint32 **runs_out, SiftErrBuf *err);
extern const SiftPendDelIndex *sift_f2b_hook_slot_bridge_dead(const SiftF2ScopeSlot *s);
extern SiftStatus sift_f2b_hook_mcxt_alloc_of(const void *owner_ptr, Size bytes, bool zero, void **ptr_out, SiftErrBuf *err);
extern void sift_f2b_hook_px_slot_state(const SiftF2ScopeSlot *s, const SiftPendDelIndex **px_out, bool *px_gran_built_out, bool *is_slab_out, const uint32 **px_gran_out, uint32 *px_ngran_out);
extern bool sift_f2b_hook_pdel_may_hit_granule(const SiftPendDelIndex *px, const SiftTidIndexEntry *tix);
extern SiftStatus sift_f2b_hook_px_build_granules(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint64 *tids, uint32 n, SiftErrBuf *err);
extern bool sift_f2b_hook_pend_need_mask(const SiftF2ScopeParts *p, const SiftManifestRead *mr);
extern void sift_f2b_hook_keys_mask_lookup_or_slot(SiftF2ScopeParts *p, const SiftScopeSpan *span, const SiftScopeReadMask **found_mask_out, int32 *slot_idx_out);
extern SiftStatus sift_f2b_hook_keys_mask_fill(SiftF2ScopeParts *p, int32 slot_idx, const SiftScopeSpan *span, const SiftScopeReadMask **mask_out, SiftErrBuf *err);
extern uint32 sift_f2b_hook_string_bucket(const char *key, uint32 len);
extern SiftStatus sift_f2b_hook_map_strings_get_or_init(SiftF2ScopeParts *p, const MapDispatch **existing_out, int32 *n_out, const SiftScopeMapMeasure **entries_out, MapDispatch **alloc_out, SiftErrBuf *err);
extern void sift_f2b_hook_map_part_code_get(const SiftF2ScopeSlot *s, uint16 slot, bool *known, int32 *code);
extern SiftStatus sift_f2b_hook_map_part_dict_code(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftScopeMapMeasure *m, int32 key_leaf, int32 *code, SiftErrBuf *err);
extern uint32 sift_f2b_hook_preagg_ngranules(const SiftPreaggPart *pp);
extern SiftStatus sift_f2b_hook_preagg_gran_step(Relation rel, const SiftPreaggPart *pp, int32 cube, uint32 g, uint32 dict_n, uint64 *counts, bool *inexact, bool *has_cells, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_granule_open_for_cells(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const int32 *leaves, int32 nleaves, int32 *nrows_out, void *v_buf, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_leaf_store_kind(SiftF2ScopeParts *p, int32 leaf, int32 *kind, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_granule_decode_col(const void *v_buf, int32 leaf, int32 kind, int64 *iv, double *fv, SiftStrCell *sv, bool *nl, uint8 *tag, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_copy_cstr_in(MemoryContext out_cx, const uint8 *src, uint32 len, const char **copy_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_allocset_create(const char *name, MemoryContext *cx_out, MemoryContext *cur_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_scope_cells_run_group(SiftF2Scope *sc, MemoryContext cx, MemoryContext out_cx, const SiftScopeNewest *const *order_slice, int32 count, const SiftScopeNewest *rows, const int32 *leaves, int32 nleaves, SiftF2ScopeCell *cells, SiftErrBuf *err);
extern void sift_f2b_hook_dv_entry_rows(const SiftDvDeltaEntry *e, SiftScopeRows *out);
extern void sift_f2b_hook_dv_info(const SiftDv *dv, const SiftDvDeltaEntry *prefix, int32 *ndirty, uint32 *nsel, const uint64 **sel);
extern uint32 sift_f2b_hook_dv_gran_id(const SiftDv *dv, int32 idx);
extern SiftStatus sift_f2b_hook_granule_gone(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const uint16 **rows, uint32 *n, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_dv_apply_granule(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, SiftScopeNeedMask need, const SiftDvDeltaEntry *prefix, const uint16 *rows, uint32 ng, const int32 *matches, const uint16 *missing, uint32 nmissing, SiftDvDeltaEntry *out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_slot_dirty_run(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, bool *dirty_out, SiftErrBuf *err);
extern void sift_f2b_hook_gone_state(const SiftF2ScopeParts *p, bool *any_dirty_out, bool *gone_read_out, bool *gone_many_out, bool *has_gone_out, bool *need_summary_excl_out, SiftScopeSpan *gone_loaded_out, SiftScopeSpan *gone_span_out);
extern void sift_f2b_hook_gone_set_span(SiftF2ScopeParts *p, SiftScopeSpan span);
extern void sift_f2b_hook_gone_mark_clean(SiftF2ScopeParts *p);
extern SiftStatus sift_f2b_hook_gone_begin(SiftF2ScopeParts *p, int32 *nparts, uint64 *max, const SiftScopeReadMask **mask, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_gone_prime_batch(SiftF2ScopeParts *p, int32 a, int32 b, const SiftScopeReadMask *m, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_gone_slot_granules(SiftF2ScopeParts *p, int32 idx, const SiftScopeReadMask *mask, uint32 **grans, uint32 *ng, SiftErrBuf *err);
extern SiftF2ScopeSlot *sift_f2b_hook_parts_slot_ptr(SiftF2ScopeParts *p, int32 idx);
extern SiftStatus sift_f2b_hook_gone_materialize_begin(SiftF2ScopeParts *p, uint32 total, void **rowset, void **page, void **old_cx, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_gone_materialize_gran(SiftF2ScopeParts *p, void *rowset, void *page, int32 slot_idx, uint32 g, const uint16 *rows, uint32 n, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_gone_materialize_end(SiftF2ScopeParts *p, void *rowset, void *page, void *old_cx, bool ok, uint32 ngran, SiftErrBuf *err);
extern bool sift_f2b_hook_gone_cacheable(const SiftF2ScopeParts *p);
extern bool sift_f2b_hook_gone_cache_has_span(const SiftF2ScopeParts *p, int64 key, SiftScopeSpan span);
extern SiftStatus sift_f2b_hook_gone_meta_key_months(const SiftF2ScopeParts *p, int64 key, bool *has_meta_out, bool *key_found_out, uint32 *nmonths_out, int32 **months_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_gone_excl_keys(const SiftF2ScopeParts *p, uint32 *nkeys_out, int64 **keys_out, bool *ok_out, SiftErrBuf *err);
extern SiftF2ScopeParts *sift_f2b_hook_sc_parts(const SiftF2Scope *sc);
extern SiftStatus sift_f2b_hook_dv_delta_sink(SiftF2ScopeParts *p, int64 scope_key, SiftScopeSpan span, SiftF2sSink *k, bool *ok_out, SiftErrBuf *err);
extern struct SiftF2ScopeRowSet *sift_f2b_hook_gone_rowset(const SiftF2ScopeParts *p);
extern SiftStatus sift_f2b_hook_gone_cache_get(const SiftF2ScopeParts *p, int64 scope_key, SiftScopeSpan span, SiftScopeCubeAcc *out, int32 *what_out, bool *hit_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_gone_cache_put(const SiftF2ScopeParts *p, int64 scope_key, SiftScopeSpan span, const SiftScopeCubeAcc *cube, SiftErrBuf *err);
extern uint64 sift_f2b_hook_scube_row_count(const SiftScopeCubeAcc *cube);
extern void sift_f2b_hook_added_keyset_info(const SiftF2ScopeParts *p, const SiftF2Rel *f, int32 *nkey_out, int32 *key_col0_out, int32 *time_leaf_out, int64 *time_unit_out, int32 *member_leaf_out, SiftScopeSpan *added_span_out, bool *can_member_prune_out);
extern SiftStatus sift_f2b_hook_added_keyset_time(SiftF2ScopeParts *p, const SiftF2Rel *f, int32 time_leaf, bool has_lo, int64 lo_val, bool has_hi, int64 hi_val, SiftF2KeySet *ks, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_added_keyset_member_pm(SiftF2ScopeParts *p, const SiftManifestRead *mr, uint32 *nmembers_out, const int64 **member_ids_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_owns_any_fkeys(SiftF2ScopeParts *p, int64 m, bool *owns_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_added_keyset_member_apply(SiftF2ScopeParts *p, const SiftF2Rel *f, int32 member_leaf, bool use_in, const int64 *vals, uint32 nvals, int64 lo, int64 hi, SiftF2KeySet *ks, bool *any_out, SiftErrBuf *err);
extern struct SiftF2ScopeRowSet *sift_f2b_hook_added_rowset(const SiftF2ScopeParts *p);
extern void sift_f2b_hook_added_run_time_null(const struct SiftF2ScopeRowSet *a, uint32 run, uint32 *first_out, uint32 *last_out, const uint8 **time_null_out);
extern void sift_f2b_hook_added_keys_info(const SiftF2ScopeParts *p, uint32 *nkey_edits_out, Size *key_edits_stride_out, const uint8 **key_edits_ptr_out, uint32 *ankeys_out, const int64 **key_val_out, const uint32 **key_off_out);
extern void sift_f2b_hook_added_top_ring_info(const SiftF2ScopeParts *p, int32 ring, int32 *nrings_out, const int64 **val_out, const uint8 **vnull_out, const uint32 **run_first_out, const uint32 **src_out, const uint32 **g_out, const uint32 **row_out);
extern SiftStatus sift_f2b_hook_added_cells_group(SiftF2ScopeParts *p, MemoryContext cx, MemoryContext out_cx, const SiftF2ScopeAdded *const *group, int32 count, const SiftF2ScopeAdded *rows, const SiftScopeNewest *as_rows, const int32 *leaves, int32 nleaves, SiftF2ScopeCell *cells, SiftErrBuf *err);
extern bool sift_f2b_hook_delta_mode_dirty(const SiftF2Scope *sc);
extern void sift_f2b_hook_delta_shape(const SiftF2Scope *sc, SiftScopeShape *shape_out);
extern SiftStatus sift_f2b_hook_delta_key_ctx(SiftF2Scope *sc, int64 key, SiftScopeShape *shape_out, bool *unfiltered_excl_out, const int64 **changed_out, uint32 *nchanged_out, bool *has_added_cb_out, bool *has_root_out, void *root_buf, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_delta_key_cube_unchanged(SiftF2Scope *sc, const void *root_buf, bool has_root, int64 key, const SiftScopeQueryNeeds *qq, SiftScopeCubeAcc *out, bool *exact_out, bool *have_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_delta_key_cube_changed(SiftF2Scope *sc, const void *root_buf, bool has_root, int64 key, const SiftScopeQueryNeeds *qq, const int64 *changed, uint32 nchanged, SiftScopeCubeAcc *out, bool *exact_out, bool *have_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_delta_slice_cube(SiftF2Scope *sc, int64 key, const SiftScopeQueryNeeds *q, int64 lo, int64 hi, SiftScopeCubeAcc *out, bool *has_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_delta_take_out(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *sub, const SiftScopeQueryNeeds *q, bool *ok_out, SiftErrBuf *err);
extern void sift_f2b_hook_scube_flatten_leaves(SiftScopeCubeAcc *cube);
extern SiftStatus sift_f2b_hook_scube_merge(SiftScopeCubeAcc *dst, const SiftScopeCubeAcc *src, SiftErrBuf *err);
extern void sift_f2b_hook_scube_time_info(const SiftScopeCubeAcc *cube, bool *has_time_out, int64 *time_min_out, int64 *time_max_out);
extern SiftStatus sift_f2b_hook_scube_dset_append(SiftScopeCubeAcc *out, uint32 d, int64 id, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_delta_months_live(SiftF2Scope *sc, int64 key, uint32 *nchanged_out, int32 **months_out, uint32 *nm_out, SiftErrBuf *err);
extern void sift_f2b_hook_delta_range_meta_info(const SiftF2Scope *sc, bool *unfiltered_excl_out, int32 *time_leaf_out, bool *has_dayblocks_out, bool *want_dist_days_out, uint32 *nchanged_out, bool *need_summary_excl_out, bool *any_dirty_out, bool *has_l2_year_out, bool *has_excl_out, bool *has_added_cb_out);
extern SiftStatus sift_f2b_hook_delta_find_root_ord(SiftF2Scope *sc, int64 key, bool *found_out, uint32 *key_ord_out, void *root_buf, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_delta_read_period_cube(SiftF2Scope *sc, int32 kind, const void *root_buf, uint32 key_ord, int32 a, int32 b, SiftScopeNeedMask need, bool unfiltered_excl, bool has_excl, SiftScopeCubeAcc *out, bool *have_out, SiftErrBuf *err);
extern SiftStatus sift_f2b_hook_delta_added_cube_span(SiftF2Scope *sc, int64 key, SiftScopeSpan span, SiftScopeCubeAcc *out, bool *has_out, SiftErrBuf *err);
extern void sift_f2b_hook_delta_dset_cand_ids(const SiftF2Scope *sc, const SiftScopeCubeAcc *cand, SiftScopeCubeAcc *out, const int64 **ids, uint32 *nent, int32 *d1m, bool *ok);
extern SiftStatus sift_f2b_hook_delta_em_day_presence(const SiftF2Scope *sc, int64 eid, int32 d0, int32 d1, bool ue, SiftMeasMask mm, bool *ar, SiftMeasMask *pr, SiftMeasMask *sk, bool *un, SiftErrBuf *err);
extern void sift_f2b_hook_delta_added_rank_info(const SiftF2Scope *sc, bool *has_added_out);

#endif /* SIFT_F2_SCOPE_F2B_HOOKS_INT_H */
