/*
 * col/f2/scope/f2b_rs_plan_ffi.h - C-to-Rust FFI declarations for fused build,
 * refresh policies, decode/overlay helpers, and hook algorithmic blocks backed
 * by sift-f2-scope-store.
 */
#ifndef SIFT_F2B_RS_PLAN_FFI_H
#define SIFT_F2B_RS_PLAN_FFI_H

#include "host_pg/ffi_pg.h"
#include "col/f2/scope/int.h"

/* build_fused.c */
typedef struct F2bFuseSpecHoldC
{
	int16		excl;
	int16		fs_excl;
	uint32		spec_flags;
	uint32		fs_flags;
	uint8		spec_ntopk_rings;
	uint8		fs_ntopk_rings;
	uint8		spec_ndsets;
	uint8		fs_ndsets;
	int16		spec_dset_filter_meas;
	int16		fs_dset_filter_meas;
	int16		spec_extra_leaf[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	int16		fs_extra_leaf[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	bool		dims_hold;
	uint8		pad[7];
	uint64		parts_rows;
	uint64		fs_nrows;
} F2bFuseSpecHoldC;

/* ent.c */
typedef struct F2bDecodeSelInC
{
	uint32		need;
	uint32		dflags;
	int32		excl_leaf;
	uint32		g;
	uint32		phys_first;
	uint32		base;
	uint32		mem_gidx;
	int16		dset_filter_meas;
	uint8		ndsets;
	bool		has_at;
	bool		r_want_filter;
	bool		em_needed;
	bool		has_mem_gidx;
	bool		has_pm;
	bool		has_mem_codec;
	uint8		pad[3];
	SiftMeasMask meas_mask;
	SiftMeasMask map_mask;
} F2bDecodeSelInC;

typedef struct F2bDecodeSelPlanC
{
	uint32		project_need;
	bool		want_filter;
	bool		batch;
	bool		reuse;
	bool		member_first;
	uint8		dset_p1;
	uint8		pad[3];
} F2bDecodeSelPlanC;

/* f2b_pg_hooks{7,9,11,13}.c */
typedef struct F2bScopeRefIdC
{
	uint16		scope_ord;
	uint8		flags;
	uint8		pad;
	uint32		header_blk;
	uint64		meta_gen;
} F2bScopeRefIdC;

typedef struct F2bCfgColMetaC
{
	int32		parent;
	uint32		flags;
	uint16		lanes;
	uint16		lane;
	uint8		kind;
	uint8		store;
	uint8		col_type;
	bool		has_path;
	bool		kept;
	bool		is_key_order;
	uint8		pad[2];
} F2bCfgColMetaC;

#endif
