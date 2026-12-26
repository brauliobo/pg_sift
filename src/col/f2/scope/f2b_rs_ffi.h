/*
 * col/f2/scope/f2b_rs_ffi.h - internal C-to-Rust FFI declarations for
 * safe Rust migrations in sift-f2-scope-store.
 */
#ifndef SIFT_F2B_RS_FFI_H
#define SIFT_F2B_RS_FFI_H

#include "host_pg/ffi_pg.h"
#include "col/f2/scope/int.h"

/* bridge.c, am.c, col/scope/decl.c */
extern void sift_rs_f2b_btree_memo_inval(uint32 hashvalue);

/* lineage_handoff.c */
struct SiftLineageGranMap;
struct ScopeGenerationRunV3;
struct ScopePartitionV3;
struct SiftScopeGenSwap;

/* list_meas.c */
typedef struct ListEnumLeafFfi
{
	int32		phys;
	bool		is_code;
	uint8		pad[3];
	const uint32 *code;
	const bool *cnull;
	const SiftStrCell *cells;
	const uint8 *tags;
	int32		target_code[SIFT_SCOPE_LIST_ENUM_MAX];
} ListEnumLeafFfi;

/* over.c & over_delta.c */
typedef struct DvSigStampFfi
{
	uint64		part_gen;
	uint64		dv_gen;
	uint64		lsn;
	uint64		count;
	uint32		pages;
	uint32		pad;
} DvSigStampFfi;

/* route.c */
struct SiftScopeRoutePart;
typedef SiftStatus (*RouteReadSecFn) (void *rel, const void *part, const void *sec, uint64 off, uint64 len, uint8 *dst, SiftErrBuf *err);
typedef SiftStatus (*RouteZstdDecompFn) (const uint8 *src, Size clen, uint8 *dst, Size rawlen, bool *ok_out, SiftErrBuf *err);
typedef uint32 (*RouteCrc32cFn) (const uint8 *data, Size len);

/* sibling_preagg.c */
typedef struct SiblingMatchInFfi
{
	uint8		cd_flags;
	uint8		cd_ndims;
	uint8		cd_nmeas;
	uint8		cd_bin_meas;
	uint32		pad0;
	const uint16 *cd_dim_leaf;
	const uint8 *cd_dim_kind;
	const uint16 *cd_meas_leaf;
	const uint8 *cd_meas_kind;
	double		cd_bin_cut[2];
	int32		member_leaf;
	int32		time_leaf;
	bool		time_is_date;
	bool		has_maps;
	uint16		map_first_slot;
	int32		map_key_leaf;
	int32		map_val_leaf;
	uint16		scope_ndims;
	uint16		scope_nmeas;
	const int16 *dim_leaves;
	const uint8 *dim_kinds;
	const bool *dim_is_date;
	const int16 *meas_leaves;
	SiftMeasMask float_meas;
	SiftMeasMask map_slot_mask;
	uint32		nmap_checks;
	uint32		pad1;
	const bool *map_has_bins;
	const double (*map_bin_cuts)[2];
} SiblingMatchInFfi;

typedef struct SiblingMatchOutFfi
{
	bool		matched;
	uint8		pad0[3];
	int32		member_dim;
	int32		time_dim;
	int32		key_dim;
	int32		map_meas_idx;
	int32		dim_map[SIFT_SCOPE_DIMS_CAP];
	int32		meas_map[SIFT_SCOPE_MEAS_CAP];
	int32		meas_from_dim[SIFT_SCOPE_MEAS_CAP];
} SiblingMatchOutFfi;

/* twohop.c */
struct SiftScopeSpool;
struct SiftMemTracker;

/* lineage_handoff.c full exec */
struct SiftLineageEvent;
struct SiftLineageLog;
struct SiftHandoffAffPart;
struct SiftHandoffRemap;
struct ScopeRootV3;
struct SiftScopeNewPart;

typedef struct CLineageHandoffOut
{
	bool		ok;
	bool		any_remapped;
	uint8		pad0[2];
	uint32		new_nparts;
	uint64		new_total_g;
	uint64		new_max_gen;
	uint32		nproduced_added;
	uint32		nextra_added;
	uint32		min_extra_added;
	uint32		ngen_swaps;
	uint32		nrem_retired;
	uint32		affected_count;
	uint32		runs_read;
	uint32		v3_part_dir_len;
	struct SiftScopeNewPart *extra_added;
	uint64	   *extra_added_bytes;
	uint64	   *rem_retired;
	struct SiftScopeGenSwap *gen_swaps;
	SiftScopePartMapEntry *new_parts;
	uint64	   *owners;
	uint32	   *remap;
	uint8	   *v3_part_dir_data;
} CLineageHandoffOut;

typedef SiftStatus (*LhMapHoldsFn) (const struct SiftLineageEvent *ev, const struct SiftLineageGranMap *gm,
									const void *absorbed, uint64 read_bloom, bool *ok_out, SiftErrBuf *err);
typedef SiftStatus (*LhV3FindPartFn) (const void *old, uint64 part_id, bool *found_out, uint64 *pidx_out,
									  struct ScopePartitionV3 *pdir_out, SiftErrBuf *err);
typedef SiftStatus (*LhV3RemapFn) (const void *old, const struct SiftF2PartDiff *diff, const struct SiftLineageLog *log,
								   struct SiftHandoffAffPart *aff, uint32 naff, uint32 naff_runs,
								   struct ScopeGenerationRunV3 *runs, uint64 read_bloom, bool *ok_out,
								   struct SiftHandoffRemap *out, SiftErrBuf *err);
typedef uint32 (*LhV3CrcFn) (const uint8 *buf, uint64 len);

/* sibling_preagg.c full decode & eligibility */
typedef struct PreaggGranWireFfi
{
	uint32		cell_size;
	uint32		cd_ndims;
	uint32		cd_nmeasures;
	uint32		member_dim;
	uint32		time_dim;
	uint32		key_dim;
	int32		map_meas_idx;
	uint32		scope_ndims;
	uint32		scope_nmeas;
	bool		has_maps;
	bool		has_time;
	uint8		pad0[2];
	int64		time_unit;
	SiftMeasMask float_meas;
	SiftMeasMask bin_meas;
	SiftMeasMask map_slot_mask;
	int32		dim_map[SIFT_SCOPE_DIMS_CAP];
	uint8		dim_kinds[SIFT_SCOPE_DIMS_CAP];
	int32		meas_map[SIFT_SCOPE_MEAS_CAP];
	int32		meas_from_dim[SIFT_SCOPE_MEAS_CAP];
} PreaggGranWireFfi;

/* list_meas.c full exec */
typedef struct ListColMetaFfi
{
	int32		parent;
	uint32		flags;
	uint8		kind;
	uint8		store;
	uint8		col_type;
	bool		is_map_key;
	bool		kept;
	bool		selected;
	bool		has_cut;
	uint8		pad0;
	double		bin_cut[2];
} ListColMetaFfi;

typedef struct ListP1ColFfi
{
	bool		dict_overflow;
	bool		has_exc;
	uint8		pad0[2];
	uint32		dict_n;
	const uint64 *dict_freq;
	const char *const *dict_str;
	const uint32 *dict_len;
} ListP1ColFfi;

typedef void (*ListEnumAddFn) (void *add_ctx, uint32 cand_idx, const char *s, uint32 len);
typedef SiftStatus (*ListScanPartCb) (void *ctx, uint32 part_idx, uint16 parent_leaf, uint16 val_leaf,
									  const uint16 *cand_leaves, uint32 ncands, bool *cand_bad, bool *cand_exact,
									  void *add_ctx, ListEnumAddFn add_fn, SiftErrBuf *err);

/* over.c, over_delta.c, route.c rowset/cache/probe exec */
struct SiftF2ScopeRowSet;
struct SiftSlabCacheEntry;
struct SiftDvDeltaEntry;

typedef SiftStatus (*SlabOwnsAnyFn) (void *arg, int64 member, bool *owns_out, SiftErrBuf *err);
typedef SiftStatus (*RouteEditedOwnsFn) (void *ctx, int64 member, const int64 *skeys, uint32 nkeys, bool *hit_out, SiftErrBuf *err);
typedef SiftStatus (*RouteCkptLookupFn) (void *ctx, int64 member, int64 *buf, uint32 cap, uint32 *got_out, SiftErrBuf *err);

/* dims.c, slot.c, ent.c exec */
typedef struct DimColMetaFfi
{
	int32		parent;
	uint32		flags;
	uint16		lanes;
	uint16		lane;
	uint8		parent_kind;
	uint8		kind;
	uint8		store;
	uint8		col_type;
	bool		is_present;
	bool		is_map_key;
	bool		has_path;
	bool		is_jkey;
	bool		is_key_order;
	bool		kept;
	bool		plain_leaf;
	bool		inexact;
	bool		present;
	bool		absent;
	uint8		pad0[6];
} DimColMetaFfi;

typedef SiftStatus (*EntOwnsFn) (void *arg, int64 member, int64 key, bool *owns_out, SiftErrBuf *err);

/* ctree_open, fast_flip, mpost v3 extract */
struct ScopeChunkTreeHdr;
struct ScopeChunkReader;
struct F2bFlipSpan;

/* cur.c, am.c, scope.c, bridge.c state machines */
typedef SiftStatus (*BridgeCovLookupFn) (void *ctx, uint64 gen_id, bool *found_out, uint64 *old_gens_out,
										 uint64 *old_rows_out, uint32 *nold_out, uint64 *new_gens_out,
										 uint32 *nnew_out, SiftErrBuf *err);

/* hooks_exec_ffi: map measures, handoff L1/L0, dims P1, lineage, fast-flip fill, impact, slice budget */
struct SiftScopeMapMeasure;
struct SiftStrCell;
struct SiftScopeL1Node;
struct SiftP1ScopeCol;
struct SiftDimCand;
struct SiftLineageEvent;
struct SiftLineageLogHdr;
struct SiftScopeImpactPlan;

typedef struct FlipFillOpC
{
	uint8		kind;
	uint8		pad[7];
	uint64		src_off;
	uint64		dst_off;
	uint64		len;
} FlipFillOpC;

typedef struct ImpactPartInfoC
{
	uint64		part_gen;
	uint32		ngranules;
	uint32		dirty_granules;
	uint64		nrows;
	uint64		ndead;
	uint64		nbytes;
	bool		has_col_delta;
	uint8		pad[7];
} ImpactPartInfoC;

typedef struct InputSliceAccC
{
	uint64		rows;
	uint64		pages;
	uint64		max_gen;
	uint32		granules;
	uint32		ndistinct_parts;
	uint64		first_part_id;
	uint64		last_part_id;
	bool		multi_part_ids;
	uint8		pad[7];
} InputSliceAccC;

/* hooks_exec2_ffi: absorb, cow extents/root, v3 scan, pair pages/patch, member batch, readiness/tail */
struct SiftScopeAbsorbedCell;
struct ScopeChunkExtent;
struct ScopePartitionV3;
struct SiftScopeMemberKey;

typedef struct V3ManifestItemC
{
	uint64		part_id;
	uint64		manifest_gen;
	uint64		total_rows;
	uint32		nparts;
	bool		at_watermark;
	uint8		pad[3];
} V3ManifestItemC;

typedef struct V3ReadBatchC
{
	uint64		runs_off;
	uint32		runs_cnt;
	uint32		pad;
} V3ReadBatchC;

#include "col/f2/scope/f2b_rs_plan_ffi.h"

#endif
