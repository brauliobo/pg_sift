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

/* route.c */
typedef SiftStatus (*RouteReadSecFn) (void *rel, const void *part, const void *sec, uint64 off, uint64 len, uint8 *dst, SiftErrBuf *err);
typedef SiftStatus (*RouteZstdDecompFn) (const uint8 *src, Size clen, uint8 *dst, Size rawlen, bool *ok_out, SiftErrBuf *err);
typedef uint32 (*RouteCrc32cFn) (const uint8 *data, Size len);

/* twohop.c */

/* lineage_handoff.c full exec */
struct SiftLineageEvent;
struct SiftLineageLog;
struct SiftHandoffAffPart;
struct SiftHandoffRemap;

typedef SiftStatus (*LhMapHoldsFn) (const struct SiftLineageEvent *ev, const struct SiftLineageGranMap *gm,
									const void *absorbed, uint64 read_bloom, bool *ok_out, SiftErrBuf *err);
typedef SiftStatus (*LhV3FindPartFn) (const void *old, uint64 part_id, bool *found_out, uint64 *pidx_out,
									  struct ScopePartitionV3 *pdir_out, SiftErrBuf *err);
typedef SiftStatus (*LhV3RemapFn) (const void *old, const struct SiftF2PartDiff *diff, const struct SiftLineageLog *log,
								   struct SiftHandoffAffPart *aff, uint32 naff, uint32 naff_runs,
								   struct ScopeGenerationRunV3 *runs, uint64 read_bloom, bool *ok_out,
								   struct SiftHandoffRemap *out, SiftErrBuf *err);
typedef uint32 (*LhV3CrcFn) (const uint8 *buf, uint64 len);

typedef void (*ListEnumAddFn) (void *add_ctx, uint32 cand_idx, const char *s, uint32 len);
typedef SiftStatus (*ListScanPartCb) (void *ctx, uint32 part_idx, uint16 parent_leaf, uint16 val_leaf,
									  const uint16 *cand_leaves, uint32 ncands, bool *cand_bad, bool *cand_exact,
									  void *add_ctx, ListEnumAddFn add_fn, SiftErrBuf *err);

/* over.c, over_delta.c, route.c rowset/cache/probe exec */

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

/* cur.c, am.c, scope.c, bridge.c state machines */
typedef SiftStatus (*BridgeCovLookupFn) (void *ctx, uint64 gen_id, bool *found_out, uint64 *old_gens_out,
										 uint64 *old_rows_out, uint32 *nold_out, uint64 *new_gens_out,
										 uint32 *nnew_out, SiftErrBuf *err);

/* hooks_exec_ffi: map measures, handoff L1/L0, dims P1, lineage, fast-flip fill, impact, slice budget */
struct SiftLineageEvent;

/* hooks_exec2_ffi: absorb, cow extents/root, v3 scan, pair pages/patch, member batch, readiness/tail */
struct ScopePartitionV3;

#endif
