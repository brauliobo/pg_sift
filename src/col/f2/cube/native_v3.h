/*
 * col/f2/cube/native_v3.h - Format 2.3 native partition-local ScopeRootV3
 * (SEC_SCOPE_PART_DIR 0x041C, SEC_SCOPE_PART_CUBES 0x041D,
 *  SEC_SCOPE_KEY_PART_ROUTE 0x0422).
 */
#ifndef SIFT_COL_CUBE_NATIVE_V3_H
#define SIFT_COL_CUBE_NATIVE_V3_H

#include "col/f2/cube/int.h"
#include "col/f2/cube/part_contrib.h"

/* Open and validate Format 2.3 native sections on a SiftScopeMeta */
extern bool sift_v3_meta_open(SiftScopeMeta *m, bool lazy);

/* Direct (partition_id, partition_local_granule) -> (part_gen, physical_granule) */
extern bool sift_v3_part_dir_find_at(const SiftScopeMeta *m, uint64 partition_id, uint64 *pidx_out, ScopePartitionV3 *out);
extern bool sift_v3_part_dir_find(const SiftScopeMeta *m, uint64 partition_id, ScopePartitionV3 *out);
extern bool sift_v3_resolve_local(const SiftScopeMeta *m, uint64 partition_id,
								  uint64 local_granule, uint64 *part_gen,
								  uint32 *physical_granule);

/* Backwards-compatible part directory accessors over SEC_SCOPE_PART_DIR */
extern void sift_v3_part_at(const SiftScopeMeta *m, uint32 i, SiftScopePartMapEntry *out);
extern uint32 sift_v3_part_phys_first_at(const SiftScopeMeta *m, uint32 i);
extern uint64 sift_v3_part_owner_at(const SiftScopeMeta *m, uint32 i);
extern void sift_v3_copy_parts(const SiftScopeMeta *m, SiftScopePartMapEntry *parts, uint64 *owners, uint32 *phys_first);
extern bool sift_v3_gidx_part(const SiftScopeMeta *m, uint64 gidx, uint64 *part_gen, uint32 *physical_granule);
extern uint64 sift_v3_granule_part_id(const SiftScopeMeta *m, uint64 gidx);

/* Emit SEC_SCOPE_PART_DIR, SEC_SCOPE_KEY_PART_ROUTE, SEC_SCOPE_PART_CUBES */
extern void sift_v3_emit_part_dir(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec,
								  const SiftEmit *em, const SiftScopeMetaHeader *hdr);
extern void sift_v3_emit_part_cubes(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec,
									const SiftScopeSection *pcontrib);

/* Key-to-partition route lookup and on-demand partition cube readers */
static inline bool
sift_v3_key_is_part_local(const SiftScopeMeta *m, uint32 key_ord)
{
	return sift_scope_is_native_v3(m) && key_ord < m->hdr.nkeys &&
		(sift_scope_root_at(m, key_ord, &(SiftScopeL2Root) {0})->flags & SIFT_L2_PART_LOCAL) != 0;
}
extern bool sift_v3_route_read_hdr(const SiftScopeMeta *m, ScopeKeyPartRouteHdr *hdr);
extern void sift_v3_route_key_range(const SiftScopeMeta *m, const ScopeKeyPartRouteHdr *hdr,
									uint32 key_ord, uint32 *lo_out, uint32 *hi_out);
extern bool sift_v3_key_cube_needs(const SiftScopeMeta *m, uint32 key_ord, int32 month,
								   bool distinct, bool dim_bins, SiftScopeCubeAcc *out);
extern bool sift_v3_key_year_cube(const SiftScopeMeta *m, uint32 key_ord, int32 year,
								  bool distinct, SiftScopeCubeAcc *out);
extern bool sift_v3_key_dayrange_cube(const SiftScopeMeta *m, uint32 key_ord,
									  int32 lo_day, int32 hi_day, SiftScopeCubeAcc *out);
extern bool sift_v3_key_days_cubes(const SiftScopeMeta *m, uint32 key_ord,
								   int32 lo_day, int32 hi_day, SiftScopeCubeAcc *day, bool *has);
extern bool sift_v3_excl_cube(const SiftScopeMeta *m, uint32 key_ord, int32 month,
							  bool distinct, SiftScopeCubeAcc *out);
extern bool sift_v3_excl_year_cube(const SiftScopeMeta *m, uint32 key_ord, int32 year,
								   bool distinct, SiftScopeCubeAcc *out);
extern bool sift_v3_excl_dayrange_cube(const SiftScopeMeta *m, uint32 key_ord,
									   int32 lo_day, int32 hi_day, SiftScopeCubeAcc *out);
extern bool sift_v3_excl_days_cubes(const SiftScopeMeta *m, uint32 key_ord,
									int32 lo_day, int32 hi_day, SiftScopeCubeAcc *day, bool *has);
extern uint32 sift_v3_key_months(const SiftScopeMeta *m, uint32 key_ord, int32 **months);
extern uint32 sift_v3_excl_months(const SiftScopeMeta *m, uint32 key_ord, int32 **months);

/* Refresh & merge helpers for native v3 partition cubes */
extern void sift_v3_contrib_span(const SiftScopeMeta *m, uint32 ord, const SiftScopeSection **blob_sec,
								 uint64 *dir_off, bool *is_v3, uint32 *lo, uint32 *hi);
extern void sift_v3_contrib_entry_at(const SiftScopeMeta *m, bool is_v3, uint64 dir_off, uint32 idx,
									 uint64 *part_id, uint64 *cube_off, uint32 *cube_len);
extern bool sift_v3_load_cold(const SiftScopeMeta *old, const SiftScopeL2Root *r, uint32 old_ord,
							  const uint64 *dirty_parts, uint32 ndirty_parts, SiftScopeShape shape,
							  SiftScopeCubeAcc **kept_all, SiftScopeMonthTable **kept_months,
							  SiftScopeDayTable **kept_days, SiftKeyExcl **kept_excl);

/* Verification: exact unreachable bytes in SEC_SCOPE_PART_CUBES (v3) or SEC_SCOPE_PART_CONTRIB (v2) */
extern uint64 sift_v3_unreachable_bytes(const SiftScopeMeta *m);

/* Compaction lineage handoff: update ScopeGenerationRunV3 in-place (zero global remap array) */
extern bool sift_v3_build_part_dir_buf(const SiftScopePartMapEntry *parts, const uint64 *owners,
									   const uint32 *phys_first, uint32 nparts, uint64 owner_gen,
									   uint64 epoch, uint16 root_flags, const ScopeStreamV3 *streams,
									   uint32 nstreams, StringInfo out);
extern uint32 sift_v3_part_dir_crc(const char *buf, uint64 len);

#endif							/* SIFT_COL_CUBE_NATIVE_V3_H */
