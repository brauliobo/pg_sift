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
#include "col/f2/scope/storage.h"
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
extern void sift_rs_f2b_unnamed_xact_end(bool is_abort);
extern void sift_rs_f2b_unnamed_subxact_end(bool is_abort_sub, bool is_commit_sub, SubTransactionId my_subid, SubTransactionId parent_subid);
extern void sift_rs_f2b_xs_add(SiftScopeExecStats *into, const SiftScopeExecStats *x);

/* Wave 2A Rust FFI entrypoints */
extern void sift_rs_f2b_bridge_xact_end(void);
extern void sift_rs_f2b_bridge_subxact_end(bool is_abort, bool is_commit, SubTransactionId my_subid, SubTransactionId parent_subid);
extern void sift_rs_f2b_bridge_unlink(const void *owner);

/* Batch 2B ABI asserts + entrypoints + hooks */
StaticAssertDecl(sizeof(ScopeOptSubEntry) == 32, "ScopeOptSubEntry Rust ABI parity");
StaticAssertDecl(sizeof(ScopeCowSpan) == 56, "ScopeCowSpan Rust ABI parity");
StaticAssertDecl(sizeof(ScopeCowDir) == 16, "ScopeCowDir Rust ABI parity");
StaticAssertDecl(sizeof(ScopeHotSubKey) == 32, "ScopeHotSubKey Rust ABI parity");
StaticAssertDecl(sizeof(SiftManifestScopeRef) == 16, "SiftManifestScopeRef Rust ABI parity");

/* Batch 2C ABI asserts + entrypoints + hooks (chunk_tree + chunk_pack) */
StaticAssertDecl(sizeof(ScopeChunkReader) == 31368, "ScopeChunkReader Rust ABI parity");
StaticAssertDecl(sizeof(ScopeSubLruSlot) == 32, "ScopeSubLruSlot Rust ABI parity");
StaticAssertDecl(sizeof(ScopeSubIdxWin) == 1048, "ScopeSubIdxWin Rust ABI parity");
StaticAssertDecl(sizeof(ScopeOptCache) == 4256, "ScopeOptCache Rust ABI parity");
StaticAssertDecl(sizeof(ScopeStreamChunkPlan) == 48, "ScopeStreamChunkPlan Rust ABI parity");
#ifdef SIFT_TESTING
StaticAssertDecl(sizeof(SiftScopeChunkStats) == 232, "SiftScopeChunkStats Rust ABI parity");
#endif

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

extern void sift_rs_f2b_probe_cache_inval(uint32 hash);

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

#endif /* SIFT_F2_SCOPE_F2B_HOOKS_INT_H */
