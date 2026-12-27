#ifndef SIFT_PREAGG_V2_H
#define SIFT_PREAGG_V2_H
extern void (*const sift_vtbl_f2_scope_host_pg[])(void);
extern void (*const sift_vtbl_f2_storage_host_pg[])(void);
#include <math.h>
#include "core/runtime.h"
#include "core/ffi.h"
#include "core/cpu.h"
#include <stdint.h>
#include "core/host.h"
#include "col/granule/granule.h"
#define SIFT_PREAGG_MAGIC		UINT32_C(0x32474150)	/* "PAG2" */
#define SIFT_PREAGG_V2_VERSION		2
#define SIFT_PREAGG_V2_SKETCH_VERSION	3
#define SIFT_PREAGG_V2_PACKED_VERSION	4
#define SIFT_PREAGG_VERSION		5
#define SIFT_PREAGG_SKETCH_VERSION	6
#define SIFT_PREAGG_PACKED_VERSION	7
#define SIFT_PREAGG_SOA_VERSION		8
#define SIFT_PREAGG_SEEK_VERSION	9
#define SIFT_PREAGG_MAX_CUBES	48
#define SIFT_PREAGG_V2_MAX_DIMS	4
#define SIFT_PREAGG_V2_MAX_MEAS	8
#define SIFT_PREAGG_V2_MAX_DIST	4
#define SIFT_PREAGG_MAX_DIMS	16
#define SIFT_PREAGG_MAX_MEAS	16
#define SIFT_PREAGG_MAX_DIST	8
#define SIFT_PREAGG_MAX_SKETCHES SIFT_PREAGG_MAX_MEAS
static inline bool
sift_preagg_version_ok(uint16 version)
{
	return version >= SIFT_PREAGG_V2_VERSION && version <= SIFT_PREAGG_SEEK_VERSION;
}
static inline bool
sift_preagg_version_is_legacy(uint16 version)
{
	return version >= SIFT_PREAGG_V2_VERSION && version <= SIFT_PREAGG_V2_PACKED_VERSION;
}
#define SIFT_PREAGG_MAX_OFF		PG_UINT32_MAX
#define SIFT_DERIVED_LEAF_BASE 0xFF00
#define SIFT_DERIVED_LEAF(i) (SIFT_DERIVED_LEAF_BASE + (i))
#define SIFT_PAG_HAS_DISTINCT	(UINT32_C(1) << 1)
#define SIFT_PAG_HAS_MULTIKEY	(UINT32_C(1) << 2)
#define SIFT_PAG_HAS_PACKED_DIST	(UINT32_C(1) << 3)
#define SIFT_PAG_NULL_PATTERNS	3
typedef struct SiftPreaggGranNulls
{
	uint16		n;
	uint16		pat[SIFT_PAG_NULL_PATTERNS];
} SiftPreaggGranNulls;
StaticAssertDecl(sizeof(SiftPreaggGranNulls) == 8, "SiftPreaggGranNulls keeps the PAG2 cube streams 8-byte aligned");
typedef struct SiftPreaggSecHdr
{
	uint32		magic;
	uint16		version;
	uint16		ncubes;
	uint32		ngranules;
	uint32		flags;			/* SIFT_PAG_* */
	uint64		cubes_off;		/* SiftPreaggCubeDesc[ncubes], 8-byte aligned */
	uint64		dist_off;		/* the stream of distinct sets and sketch blobs (0: none) */
} SiftPreaggSecHdr;
StaticAssertDecl(sizeof(SiftPreaggSecHdr) == 32, "SiftPreaggSecHdr must be 32 bytes (PAG2 wire v2..v7)");
typedef enum SiftPreaggDimKind
{
	SIFT_PDIM_INT64 = 1,		/* int2, int4, int8, bool, date, timestamp */
	SIFT_PDIM_DICT32 = 2,		/* the code of a string in the dictionary of the part */
	SIFT_PDIM_NULLFLAG = 3,		/* of an integer column that is NULL in nearly every row: 0 where the row is NULL, 1 where it has a value; it answers IS NULL and IS NOT NULL and keeps no value */
	SIFT_PDIM_MONTH = 4,			/* calendar month id of a DATE column */
	SIFT_PDIM_TS_DAY = 5,
	SIFT_PDIM_TS_MONTH = 6,
	SIFT_PDIM_TS_MINUTE,
	SIFT_PDIM_TS_HOUR,
	SIFT_PDIM_TS_WEEK,
	SIFT_PDIM_TS_QUARTER,
	SIFT_PDIM_TS_YEAR,
	SIFT_PDIM_DATE_DAY,
	SIFT_PDIM_DATE_MONTH,
	SIFT_PDIM_DATE_MINUTE,
	SIFT_PDIM_DATE_HOUR,
	SIFT_PDIM_DATE_WEEK,
	SIFT_PDIM_DATE_QUARTER,
	SIFT_PDIM_DATE_YEAR,
	SIFT_PDIM_IMAGE32
} SiftPreaggDimKind;
#define SIFT_PAG_DAY_US SIFT_DATEBIN_DAY
static inline int64
sift_preagg_trunc_stride(SiftPreaggDimKind kind)
{
	static const int64 strides[] = {SIFT_DATEBIN_DAY, SIFT_DATEBIN_MONTH, SIFT_DATEBIN_MINUTE,
		SIFT_DATEBIN_HOUR, SIFT_DATEBIN_WEEK, SIFT_DATEBIN_QUARTER, SIFT_DATEBIN_YEAR};
	return kind >= SIFT_PDIM_TS_DAY && kind <= SIFT_PDIM_DATE_YEAR ?
		strides[(kind - SIFT_PDIM_TS_DAY) % lengthof(strides)] : 0;
}
typedef enum SiftPreaggMeasKind
{
	SIFT_PMEAS_INT64 = 1,		/* exact 128-bit sum, int64 least and greatest */
	SIFT_PMEAS_NUM64 = 2,		/* a scaled numeric: the same, with the scale */
	SIFT_PMEAS_F4 = 3,			/* float4: a float8 compensated sum and the flags of NaN and infinities */
	SIFT_PMEAS_F8 = 4			/* float8: the same */
} SiftPreaggMeasKind;
#define SIFT_PCUBE_NULL_GROUPS	(UINT8_C(1) << 0)	/* some group of the cube has a NULL dimension */
#define SIFT_PCUBE_ELEMENTS		(UINT8_C(1) << 1)
#define SIFT_PCUBE_LIST			(UINT8_C(1) << 2)
#define SIFT_PCUBE_PER_FACT		(UINT8_C(1) << 3)
#define SIFT_PCUBE_ELEM_ENUM	(UINT8_C(1) << 4)	/* SIFT_PCUBE_PER_FACT cell also keeps SiftPreaggElemEnum for enum_leaf */
#define SIFT_PCUBE_ELEM_ENUM_NN (UINT8_C(1) << 5)
#define SIFT_PCUBE_KIND			(SIFT_PCUBE_ELEMENTS | SIFT_PCUBE_LIST)	/* the flags that say what a cube groups, not what its cells hold */
#define SIFT_PAG_ENUM_SLOTS		4
typedef struct SiftPreaggElemEnum
{
	uint64		hash[SIFT_PAG_ENUM_SLOTS];
	uint32		cnt[SIFT_PAG_ENUM_SLOTS];
} SiftPreaggElemEnum;
StaticAssertDecl(sizeof(SiftPreaggElemEnum) == 48, "SiftPreaggElemEnum must be 48 bytes");
static inline uint64
sift_pag_enum_hash(const char *s, uint32 len)
{
	uint64		h = sift_fmix64((uint64) len + 1);
	for (uint32 i = 0; i < len; i++)
		h = sift_fold64(h, (uint8) s[i]);
	return sift_fmix64(h) | UINT64_C(1);
}
typedef struct SiftPreaggCubeDescV2
{
	uint8		ndims;
	uint8		nmeasures;
	uint8		ndistinct;
	uint8		flags;
	uint32		gran_dir_off;
	uint64		cells_off;
	uint16		dim_leaf[SIFT_PREAGG_V2_MAX_DIMS];
	uint8		dim_kind[SIFT_PREAGG_V2_MAX_DIMS];
	uint8		meas_kind[SIFT_PREAGG_V2_MAX_MEAS];
	uint16		meas_leaf[SIFT_PREAGG_V2_MAX_MEAS];
	uint16		dist_leaf[SIFT_PREAGG_V2_MAX_DIST];
	uint32		max_groups_per_gran;
	uint8		bin_meas;
	uint8		nsketches;
	uint16		enum_leaf;
	uint8		pad[4];
	double		bin_cut[2];
} SiftPreaggCubeDescV2;
StaticAssertDecl(sizeof(SiftPreaggCubeDescV2) == 88, "SiftPreaggCubeDescV2 must be 88 bytes (PAG2 wire v2..v4)");
typedef struct SiftPreaggCubeDesc
{
	uint8		ndims;			/* 0: the cube of all rows */
	uint8		nmeasures;
	uint8		ndistinct;
	uint8		flags;			/* SIFT_PCUBE_* */
	uint32		gran_dir_off;	/* uint32 cell_first[ngranules + 1] */
	uint64		cells_off;
	uint16		dim_leaf[SIFT_PREAGG_MAX_DIMS];
	uint8		dim_kind[SIFT_PREAGG_MAX_DIMS];
	uint8		meas_kind[SIFT_PREAGG_MAX_MEAS];
	uint16		meas_leaf[SIFT_PREAGG_MAX_MEAS];
	uint16		dist_leaf[SIFT_PREAGG_MAX_DIST];
	uint32		max_groups_per_gran;
	uint8		bin_meas;		/* 1 + the measure whose values every cell counts in SiftPreaggBins, 0: none */
	uint8		nsketches;		/* version 3/6+: specs immediately before cells_off */
	uint16		enum_leaf;		/* SIFT_PCUBE_ELEM_ENUM: dict-coded string leaf of the same array */
	double		bin_cut[2];		/* the cuts c0 < c1 of the option buckets, finite (integers for an integer measure) */
} SiftPreaggCubeDesc;
StaticAssertDecl(sizeof(SiftPreaggCubeDesc) == 152, "SiftPreaggCubeDesc must be 152 bytes (PAG2 wire v5..v7)");
StaticAssertDecl(offsetof(SiftPreaggCubeDescV2, gran_dir_off) == 4 && offsetof(SiftPreaggCubeDesc, gran_dir_off) == 4,
				 "gran_dir_off must sit at byte offset 4 in both legacy and widened cube descriptors");
typedef enum SiftPreaggWireLayout
{
	SIFT_PAG_WIRE_INVALID = 0,
	SIFT_PAG_WIRE_LEGACY_V2,	/* v2..v4 RC1..RC7: 88 B CubeDescV2 + 48 B GroupHdrV2 + cell-index gran_dir */
	SIFT_PAG_WIRE_LEGACY_RC8,	/* v2..v4 RC8: 152 B CubeDesc + 144 B GroupHdr + cell-index gran_dir */
	SIFT_PAG_WIRE_COMPACT,		/* v5..v7 Format 2.4: 152 B CubeDesc + compact cells + byte-offset gran_dir */
	SIFT_PAG_WIRE_SOA			/* v8 Format 2.4: 152 B CubeDesc + SoA columnar blocks + byte-offset gran_dir */
} SiftPreaggWireLayout;
typedef enum SiftPreaggSketchKind
{
	SIFT_PSK_HLL32 = 1,
	SIFT_PSK_HLL64,
	SIFT_PSK_HLL_BYTES,
	SIFT_PSK_KLL,
	SIFT_PSK_KLL_DATE,
	SIFT_PSK_KLL_TIMESTAMP
} SiftPreaggSketchKind;
typedef struct SiftPreaggSketchSpec
{
	uint16		leaf;
	uint16		kind;
	uint16		k;
	uint16		pad;
} SiftPreaggSketchSpec;
StaticAssertDecl(sizeof(SiftPreaggSketchSpec) == 8, "SiftPreaggSketchSpec must be 8 bytes (PAG2 wire v3+)");
typedef struct SiftPreaggSketchRef
{
	uint32		off;
	uint32		len;
} SiftPreaggSketchRef;
StaticAssertDecl(sizeof(SiftPreaggSketchRef) == 8, "SiftPreaggSketchRef must be 8 bytes (PAG2 wire v3+)");
#define SIFT_PM_HAS_NAN			(UINT32_C(1) << 0)
#define SIFT_PM_HAS_PINF		(UINT32_C(1) << 1)
#define SIFT_PM_HAS_NINF		(UINT32_C(1) << 2)
#define SIFT_PM_SUM_OVERFLOW	(UINT32_C(1) << 3)
#define SIFT_PM_IS_FLOAT		(UINT32_C(1) << 4)
#define SIFT_PM_IS_NUM64		(UINT32_C(1) << 5)
#define SIFT_PM_HAS_NONNAN		(UINT32_C(1) << 6)	/* a float: min_f (and max_f without SIFT_PM_HAS_NAN) are those of the values that are not NaN, and there is one */
#define SIFT_PM_SUM_NEG_ZERO	(UINT32_C(1) << 7)	/* a float: every value is -0.0, and so is the sum, as float8pl from the first row gives */
typedef struct SiftPreaggMeasure
{
	uint64		count_nonnull;
	uint32		flags;			/* SIFT_PM_* */
	union
	{
		uint32		scale;		/* the scale of a numeric */
		uint32		special;	/* the count of the floats a subtraction cannot take from the sum (NaN, +-Inf, -0.0): without a -0.0, a sum of zero is +0.0 */
	};
	union
	{
		struct
		{
			int64		sum_lo;
			int64		sum_hi;
			int64		min_i;
			int64		max_i;
		}			i;
		struct
		{
			double		sum_hi;
			double		sum_lo;
			double		min_f;
			double		max_f;
		}			f;
	}			u;
} SiftPreaggMeasure;
StaticAssertDecl(sizeof(SiftPreaggMeasure) == 48, "SiftPreaggMeasure must be 48 bytes");
#define SIFT_PGRP_DIST_OVERFLOW	(UINT8_C(1) << 0)	/* some set of distinct values of the group is SIFT_PDIST_OVERFLOW */
typedef struct SiftPreaggGroupHdrV2
{
	uint64		row_count;
	uint8		dim_null_mask;
	uint8		flags;
	uint16		pad;
	uint32		pad2;
	int64		keys[SIFT_PREAGG_V2_MAX_DIMS];
} SiftPreaggGroupHdrV2;
StaticAssertDecl(sizeof(SiftPreaggGroupHdrV2) == 48, "SiftPreaggGroupHdrV2 must be 48 bytes (PAG2 wire v2..v4)");
typedef struct SiftPreaggGroupHdr
{
	uint64		row_count;		/* count(*) of the group, rows with a NULL measure included */
	uint16		dim_null_mask;	/* bit d: dimension d is NULL */
	uint8		flags;			/* SIFT_PGRP_* */
	uint8		pad;
	uint32		pad2;
	int64		keys[SIFT_PREAGG_MAX_DIMS];	/* the unused and the NULL ones 0; a string is the zero-extended code */
} SiftPreaggGroupHdr;
StaticAssertDecl(sizeof(SiftPreaggGroupHdr) == 144, "SiftPreaggGroupHdr must be 144 bytes (PAG2 wire v5..v7)");
#define SIFT_PDIST_EMPTY		0
#define SIFT_PDIST_DICT_BM		1	/* a bitmap over the codes [0, n) of the dictionary of the part */
#define SIFT_PDIST_U32_LIST		2	/* the codes, ascending */
#define SIFT_PDIST_I64_LIST		3	/* the values, ascending, followed by 2-bit saturating multiplicities (1, 2, >= 3) */
#define SIFT_PDIST_OVERFLOW		4	/* more than the granule's budget: the reader scans the granule */
#define SIFT_PDIST_I64_DELTA		5
#define SIFT_PDIST_INLINE_I64		7	/* single int32 value inline in ref->off, len = 0, count = mult (1..3) */
#define SIFT_PDIST_INLINE_U32		8	/* single dict code inline in ref->off, len = 0, count = 1 */
#define SIFT_PDIST_I64_DELTA_C		9	/* compact small/packed integer set: 1-byte hdr + optional varint(n) + delta/fixed + optional 2-bit mult */
#define SIFT_PDIST_I64_COUNTED		10	/* the header of SIFT_PDIST_I64_DELTA_C, then each value (delta/fixed) followed by its exact multiplicity (varint) */
#define SIFT_PDIST_MODE_MASK	UINT8_C(0x0F)
#define SIFT_PDIST_PATCHED		UINT8_C(0x80)	/* in-memory flag on mode: bytes live in SiftPreaggGran.dist */
static inline double
sift_pm_nan(const SiftPreaggMeasure *pm)
{
	return isnan(pm->u.f.sum_hi) ? pm->u.f.sum_hi : NAN;
}
static inline double
sift_pm_nan_sum(const SiftPreaggMeasure *pm)
{
	const double nan = isnan(pm->u.f.sum_lo) ? pm->u.f.sum_lo : sift_pm_nan(pm);
	return pm->count_nonnull == 1 ? nan : sift_f8_quiet(nan);
}
static inline double
sift_pm_nan_avg(const SiftPreaggMeasure *pm)
{
	return sift_f8_quiet(isnan(pm->u.f.max_f) ? pm->u.f.max_f : sift_pm_nan_sum(pm));
}
#define SIFT_PAG_DIST_LIST_MAX	64
#define SIFT_PAG_DIST_PACKED_MAX	8192
#define SIFT_PAG_DIST_BM_BITS	32768
typedef struct SiftPreaggDistRef
{
	uint32		off;			/* from SiftPreaggSecHdr.dist_off, or gran->dist when SIFT_PDIST_PATCHED */
	uint16		len;
	uint8		mode;			/* SIFT_PDIST_* */
	uint8		count;			/* SIFT_PDIST_I64_LIST: number of distinct values */
} SiftPreaggDistRef;
StaticAssertDecl(sizeof(SiftPreaggDistRef) == 8, "SiftPreaggDistRef must be 8 bytes");
#define SIFT_PAG_NBINS			5
typedef struct SiftPreaggBins
{
	uint32		n[SIFT_PAG_NBINS];
	uint32		pad;
} SiftPreaggBins;
StaticAssertDecl(sizeof(SiftPreaggBins) == 24, "SiftPreaggBins must be 24 bytes");
static inline double
sift_pag_bin_mid(const double *cut)
{
	return cut[0] / 2 + cut[1] / 2;
}
static inline uint32
sift_pag_bins_size(const SiftPreaggCubeDesc *c)
{
	return c->bin_meas != 0 ? sizeof(SiftPreaggBins) : 0;
}
static inline uint32
sift_pag_enum_size(const SiftPreaggCubeDesc *c)
{
	return ((c->flags & SIFT_PCUBE_ELEM_ENUM) ? (uint32) sizeof(SiftPreaggElemEnum) : 0) +
		((c->flags & SIFT_PCUBE_ELEM_ENUM_NN) ? SIFT_PAG_ENUM_SLOTS * (uint32) sizeof(uint32) : 0);
}
static inline uint32
sift_pag_fact_size(const SiftPreaggCubeDesc *c)
{
	return (c->flags & SIFT_PCUBE_PER_FACT) ? (uint32) (sizeof(uint64) + c->nmeasures * sizeof(SiftPreaggMeasure) + sift_pag_bins_size(c) + sift_pag_enum_size(c)) : 0;
}
static inline uint32
sift_pag_cell_ndist(const SiftPreaggCubeDesc *c)
{
	return (uint32) c->ndistinct * (c->bin_meas != 0 ? (SIFT_PAG_NBINS + 1) : 1);
}
static inline uint32
sift_pag_cell_size(const SiftPreaggCubeDesc *c)
{
	return sizeof(SiftPreaggGroupHdr) + c->nmeasures * sizeof(SiftPreaggMeasure) + sift_pag_bins_size(c) + sift_pag_fact_size(c) + sift_pag_cell_ndist(c) * sizeof(SiftPreaggDistRef) +
		c->nsketches * sizeof(SiftPreaggSketchRef);
}
StaticAssertDecl(offsetof(SiftPreaggSecHdr, magic) == 0, "SiftPreaggSecHdr.magic at offset 0");
StaticAssertDecl(offsetof(SiftPreaggSecHdr, version) == 4, "SiftPreaggSecHdr.version at offset 4");
StaticAssertDecl(offsetof(SiftPreaggSecHdr, ncubes) == 6, "SiftPreaggSecHdr.ncubes at offset 6");
StaticAssertDecl(offsetof(SiftPreaggSecHdr, cubes_off) == 16, "SiftPreaggSecHdr.cubes_off at offset 16");
StaticAssertDecl(offsetof(SiftPreaggSecHdr, dist_off) == 24, "SiftPreaggSecHdr.dist_off at offset 24");
StaticAssertDecl(offsetof(SiftPreaggCubeDescV2, gran_dir_off) == 4, "SiftPreaggCubeDescV2.gran_dir_off at offset 4");
StaticAssertDecl(offsetof(SiftPreaggCubeDescV2, cells_off) == 8, "SiftPreaggCubeDescV2.cells_off at offset 8");
StaticAssertDecl(offsetof(SiftPreaggCubeDesc, gran_dir_off) == 4, "SiftPreaggCubeDesc.gran_dir_off at offset 4");
StaticAssertDecl(offsetof(SiftPreaggCubeDesc, cells_off) == 8, "SiftPreaggCubeDesc.cells_off at offset 8");
StaticAssertDecl(offsetof(SiftPreaggGroupHdrV2, dim_null_mask) == 8, "SiftPreaggGroupHdrV2.dim_null_mask at offset 8");
StaticAssertDecl(offsetof(SiftPreaggGroupHdrV2, keys) == 16, "SiftPreaggGroupHdrV2.keys at offset 16");
StaticAssertDecl(offsetof(SiftPreaggGroupHdr, dim_null_mask) == 8, "SiftPreaggGroupHdr.dim_null_mask at offset 8");
StaticAssertDecl(offsetof(SiftPreaggGroupHdr, keys) == 16, "SiftPreaggGroupHdr.keys at offset 16");
static inline bool
sift_preagg_version_is_soa(uint16 version)
{
	return version == SIFT_PREAGG_SOA_VERSION || version == SIFT_PREAGG_SEEK_VERSION;
}
static inline bool
sift_pag_layout_is_byte_dir(SiftPreaggWireLayout layout)
{
	return layout == SIFT_PAG_WIRE_COMPACT || layout == SIFT_PAG_WIRE_SOA;
}
static inline SiftPreaggWireLayout
sift_preagg_wire_layout(const SiftPreaggSecHdr *hdr, uint32 first_gran_dir_off)
{
	if (!sift_preagg_version_ok(hdr->version) || hdr->ncubes < 1 || hdr->ncubes > SIFT_PREAGG_MAX_CUBES)
		return SIFT_PAG_WIRE_INVALID;
	if (sift_preagg_version_is_soa(hdr->version))
		return SIFT_PAG_WIRE_SOA;
	if (!sift_preagg_version_is_legacy(hdr->version))
		return SIFT_PAG_WIRE_COMPACT;
	if ((uint64) first_gran_dir_off == hdr->cubes_off + (uint64) hdr->ncubes * sizeof(SiftPreaggCubeDescV2))
		return SIFT_PAG_WIRE_LEGACY_V2;
	if ((uint64) first_gran_dir_off == hdr->cubes_off + (uint64) hdr->ncubes * sizeof(SiftPreaggCubeDesc))
		return SIFT_PAG_WIRE_LEGACY_RC8;
	return SIFT_PAG_WIRE_INVALID;
}
static inline SiftPreaggWireLayout
sift_preagg_v5_layout_from_span(const SiftPreaggCubeDesc *cd, uint32 last_dir, uint64 span)
{
	const uint64 wsize = sift_pag_cell_size(cd);
	if (last_dir == 0)
		return SIFT_PAG_WIRE_INVALID;
	if (MAXALIGN((uint64) last_dir) == span)
		return SIFT_PAG_WIRE_COMPACT;
	if (wsize > 0 && (uint64) last_dir <= span / wsize && MAXALIGN((uint64) last_dir * wsize) == span)
		return SIFT_PAG_WIRE_LEGACY_RC8;
	return SIFT_PAG_WIRE_COMPACT;
}
static inline SiftPreaggWireLayout
sift_preagg_wire_layout_buf(const void *sec, uint64 slen)
{
	SiftPreaggSecHdr hdr;
	uint32		first_gdir = 0;
	if (slen < sizeof(hdr))
		return SIFT_PAG_WIRE_INVALID;
	memcpy(&hdr, sec, sizeof(hdr));
	if (hdr.magic != SIFT_PREAGG_MAGIC || !sift_preagg_version_ok(hdr.version) ||
		hdr.ncubes < 1 || hdr.ncubes > SIFT_PREAGG_MAX_CUBES)
		return SIFT_PAG_WIRE_INVALID;
	if (sift_preagg_version_is_soa(hdr.version))
		return SIFT_PAG_WIRE_SOA;
	if (!sift_preagg_version_is_legacy(hdr.version))
	{
		if (hdr.cubes_off <= slen && (uint64) hdr.ncubes * sizeof(SiftPreaggCubeDesc) <= slen - hdr.cubes_off)
		{
			for (int k = 0; k < hdr.ncubes; k++)
			{
				SiftPreaggCubeDesc cd;
				uint32		last_dir = 0;
				uint64		next_off;
				memcpy(&cd, (const char *) sec + hdr.cubes_off + (uint64) k * sizeof(cd), sizeof(cd));
				if ((uint64) cd.gran_dir_off > slen ||
					((uint64) hdr.ngranules + 1) * sizeof(uint32) > slen - cd.gran_dir_off)
					break;
				memcpy(&last_dir, (const char *) sec + cd.gran_dir_off + (uint64) hdr.ngranules * sizeof(uint32), sizeof(last_dir));
				if (last_dir == 0)
					continue;
				if (k + 1 < hdr.ncubes)
				{
					SiftPreaggCubeDesc next_cd;
					memcpy(&next_cd, (const char *) sec + hdr.cubes_off + (uint64) (k + 1) * sizeof(next_cd), sizeof(next_cd));
					next_off = next_cd.gran_dir_off;
				}
				else
					next_off = hdr.dist_off != 0 ? hdr.dist_off : slen;
				if (cd.cells_off <= next_off && next_off <= slen)
					return sift_preagg_v5_layout_from_span(&cd, last_dir, next_off - cd.cells_off);
				break;
			}
		}
		return SIFT_PAG_WIRE_COMPACT;
	}
	if (hdr.cubes_off > slen || slen - hdr.cubes_off < 8)
		return SIFT_PAG_WIRE_INVALID;
	memcpy(&first_gdir, (const char *) sec + hdr.cubes_off + 4, sizeof(first_gdir));
	return sift_preagg_wire_layout(&hdr, first_gdir);
}
static inline uint32
sift_pag_layout_wire_cell_size(const SiftPreaggCubeDesc *c, SiftPreaggWireLayout layout)
{
	const uint32 hdr = layout == SIFT_PAG_WIRE_LEGACY_V2 ?
		(uint32) sizeof(SiftPreaggGroupHdrV2) : (uint32) sizeof(SiftPreaggGroupHdr);
	return hdr + (sift_pag_cell_size(c) - (uint32) sizeof(SiftPreaggGroupHdr));
}
static inline const SiftPreaggGroupHdr *
sift_pag_group(const SiftPreaggCubeDesc *c, const void *cells, uint32 i)
{
	return (const SiftPreaggGroupHdr *) ((const char *) cells + (uint64) i * sift_pag_cell_size(c));
}
static inline const SiftPreaggMeasure *
sift_pag_measure(const SiftPreaggCubeDesc *c, const SiftPreaggGroupHdr *grp, int m)
{
	return (const SiftPreaggMeasure *) ((const char *) grp + sizeof(*grp)) + m;
}
static inline const SiftPreaggBins *
sift_pag_bins(const SiftPreaggCubeDesc *c, const SiftPreaggGroupHdr *grp)
{
	return (const SiftPreaggBins *) ((const char *) grp + sizeof(*grp) + c->nmeasures * sizeof(SiftPreaggMeasure));
}
static inline const uint64 *
sift_pag_fact_count(const SiftPreaggCubeDesc *c, const SiftPreaggGroupHdr *grp)
{
	return (const uint64 *) ((const char *) grp + sizeof(*grp) + c->nmeasures * sizeof(SiftPreaggMeasure) + sift_pag_bins_size(c));
}
static inline const SiftPreaggMeasure *
sift_pag_fact_meas(const SiftPreaggCubeDesc *c, const SiftPreaggGroupHdr *grp, int m)
{
	return (const SiftPreaggMeasure *) ((const char *) sift_pag_fact_count(c, grp) + sizeof(uint64)) + m;
}
static inline const SiftPreaggBins *
sift_pag_fact_bins(const SiftPreaggCubeDesc *c, const SiftPreaggGroupHdr *grp)
{
	return (const SiftPreaggBins *) ((const char *) sift_pag_fact_count(c, grp) + sizeof(uint64) + c->nmeasures * sizeof(SiftPreaggMeasure));
}
static inline const SiftPreaggElemEnum *
sift_pag_fact_enum(const SiftPreaggCubeDesc *c, const SiftPreaggGroupHdr *grp)
{
	return (const SiftPreaggElemEnum *) ((const char *) sift_pag_fact_count(c, grp) + sizeof(uint64) + c->nmeasures * sizeof(SiftPreaggMeasure) + sift_pag_bins_size(c));
}
static inline const uint32 *
sift_pag_fact_enum_nn(const SiftPreaggCubeDesc *c, const SiftPreaggGroupHdr *grp)
{
	return (const uint32 *) (sift_pag_fact_enum(c, grp) + 1);
}
static inline const SiftPreaggDistRef *
sift_pag_dist(const SiftPreaggCubeDesc *c, const SiftPreaggGroupHdr *grp, int d)
{
	return (const SiftPreaggDistRef *) ((const char *) grp + sift_pag_cell_size(c)) - sift_pag_cell_ndist(c) + d;
}
static inline const SiftPreaggSketchRef *
sift_pag_sketch(const SiftPreaggCubeDesc *c, const SiftPreaggGroupHdr *grp, int s)
{
	return (const SiftPreaggSketchRef *) sift_pag_dist(c, grp, 0) - c->nsketches + s;
}
static inline const SiftPreaggDistRef *
sift_pag_bin_dist(const SiftPreaggCubeDesc *c, const SiftPreaggGroupHdr *grp, int d, int b)
{
	return sift_pag_dist(c, grp, d * (SIFT_PAG_NBINS + 1) + b);
}
#define SIFT_PREAGG_MAX_RLEAVES	16	/* the leaves of the elements a rollup declares, dimensions or measures */
typedef struct SiftPreaggDecl
{
	int			ndims;
	int			dim[SIFT_PREAGG_MAX_DIMS];
	int			nmeas;
	int			meas[SIFT_PREAGG_MAX_MEAS];
	int			ndist;
	int			dist[SIFT_PREAGG_MAX_DIST];
	int			nrdims;
	int			rdim[SIFT_PREAGG_MAX_RLEAVES];
	int			nrmeas;
	int			rmeas[SIFT_PREAGG_MAX_RLEAVES];
	int			nbuckets;		/* the option buckets: the element leaves whose values the cubes that measure them count in bins, and the cuts of each */
	int			bleaf[SIFT_PREAGG_MAX_RLEAVES];
	double		bcut[SIFT_PREAGG_MAX_RLEAVES][2];
} SiftPreaggDecl;
struct SiftColSchema;
extern bool sift_preagg_decl_disabled(const char *opt);
extern const char *sift_preagg_decl_parse(const char *opt, const struct SiftColSchema *schema, bool strict, SiftPreaggDecl *decl, bool *off);
#define sift_preagg_buckets_parse ((const char *(*)(const char *opt, const struct SiftColSchema *schema, bool strict, SiftPreaggDecl *decl)) sift_vtbl_f2_scope_host_pg[72])
#define sift_preagg_decl_any ((bool (*)(const SiftPreaggDecl *decl)) sift_vtbl_f2_scope_host_pg[83])
extern bool sift_preagg_decl_distinct(const SiftPreaggDecl *decl, int leaf);
typedef struct SiftPreaggPlan
{
	bool		packed_distinct;
	bool		extrema_counts;	/* the measures count the rows at their extremes; the cells of Format 2.0 keep 0 (unknown) */
	int			ncubes;
	int			ncols;			/* of the rows */
	uint64		exempt;			/* bit k: cube k is one the option preagg or buckets declared, which uses the explicit budget (sift_preagg_cube_declared) */
	uint64		keep_rollups;	/* bit k: declared list_lookup rollup cube kept when it folds facts or elements (facts > ngroups || rows > ngroups) */
	SiftPreaggCubeDesc cube[SIFT_PREAGG_MAX_CUBES];
	SiftPreaggSketchSpec sketches[SIFT_PREAGG_MAX_CUBES][SIFT_PREAGG_MAX_SKETCHES];
} SiftPreaggPlan;
extern bool sift_preagg_v2_plan(const SiftRows *rows, const SiftDictEnc *const *dicts, const int *gstart, int ng, SiftPreaggPlan *plan);
typedef struct SiftPreaggBuild SiftPreaggBuild;
typedef struct SiftPreaggBudget
{
	uint64		data;			/* the bytes of the granules */
	uint64		elem_data;		/* logical column-row floor for element/map cubes */
	uint64		used[2];		/* the bytes of the cells and sets of the cubes of the rows, and of the cubes of the members of the maps */
	uint64		used_exempt;
	uint64		unfolded;		/* the bytes of the per-fact rollup cells kept though they fold under two facts a cell (v2.c) */
	uint64		slack;
	uint64		cap;			/* 0: default explicit/global cap; otherwise upper bound on exempt bytes */
} SiftPreaggBudget;
typedef struct SiftPreaggShare
{
	bool		planned;
	SiftPreaggPlan plan;
	SiftPreaggBudget budget;
} SiftPreaggShare;
extern SiftPreaggBuild *sift_preagg_v2_begin(const SiftPreaggPlan *plan, uint32 ngranules, SiftPreaggBudget *budget);
#define sift_preagg_v2_add_selected ((bool (*)(SiftPreaggBuild *b, uint32 g, const SiftColIn *cols, int nrows, const SiftDictEnc *const *dicts, const bool *selected, uint64 granule_bytes)) sift_vtbl_f2_scope_host_pg[124])
extern bool sift_preagg_v2_add_granule(SiftPreaggBuild *b, uint32 g, const SiftColIn *cols, int nrows, const SiftDictEnc *const *dicts, uint64 granule_bytes);
#define sift_preagg_v2_finish ((void *(*)(SiftPreaggBuild *b, uint64 *len)) sift_vtbl_f2_storage_host_pg[296])
#define sift_preagg_v2_assemble ((void *(*)(int ncubes, const SiftPreaggCubeDesc *cube, const SiftPreaggSketchSpec (*sketches)[SIFT_PREAGG_MAX_SKETCHES], uint32 ng, uint32 flags, uint32 *const *first, const SiftPartBuf *cells, const SiftPartBuf *dist, uint64 *len)) sift_vtbl_f2_scope_host_pg[125])
struct SiftPart;
#define sift_preagg_v2_join ((void *(*)(Relation rel, struct SiftPart *const *src, int n, SiftGranuleDesc *dir, const SiftPreaggDecl *decl, uint64 *len)) sift_vtbl_f2_scope_host_pg[126])
#define sift_preagg_cube_declared ((bool (*)(const SiftPreaggDecl *decl, const SiftPreaggCubeDesc *cd)) sift_vtbl_f2_scope_host_pg[81])
typedef struct SiftPreaggSpan
{
	uint32		refs;
	uint64		cap;
	void	   *owned;
	char		data[FLEXIBLE_ARRAY_MEMBER];
} SiftPreaggSpan;
typedef struct SiftPreaggRead SiftPreaggRead;
typedef struct SiftPreaggPart
{
	const struct SiftPart *part;
	SiftPreaggSecHdr hdr;
	SiftPreaggCubeDesc cube[SIFT_PREAGG_MAX_CUBES];
	SiftPreaggSketchSpec sketches[SIFT_PREAGG_MAX_CUBES][SIFT_PREAGG_MAX_SKETCHES];
	uint64		sec_len;
	uint64		sec_base;
	uint16		sec_tag;
	SiftPreaggWireLayout wire_layout;
	SiftPreaggRead *read;
} SiftPreaggPart;
#define sift_preagg_part_open ((SiftPreaggPart *(*)(Relation rel, const struct SiftPart *part)) sift_vtbl_f2_scope_host_pg[113])
extern SiftPreaggPart *sift_preagg_part_open_section(Relation rel, const struct SiftPart *part, uint16 tag);
#define sift_preagg_part_open_embedded ((SiftPreaggPart *(*)(Relation rel, const struct SiftPart *part, uint16 tag, uint64 off, uint64 len, int nvirtual)) sift_vtbl_f2_scope_host_pg[114])
extern uint32 sift_preagg_cube_skipped_grans(Relation rel, const SiftPreaggPart *pp, int cube);
extern bool sift_preagg_gran_nulls_read(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g, SiftPreaggGranNulls *out);
struct SiftPreaggReadSpec;
struct SiftPreaggSoaGran;
typedef struct SiftPreaggGran
{
	uint32		ncells;
	uint32		granule;
	void	   *cells;
	Relation	rel;
	const SiftPreaggPart *pp;
	MemoryContext cx;
	SiftPartBuf dist;
	SiftPreaggSpan *span;
	bool		borrowed;
	bool		pruned_all;
	uint64		read_key;		/* the bounds the cells were read under, 0 for every cell */
	struct SiftPreaggSoaGran *soa;
} SiftPreaggGran;
#define sift_preagg_gran_read ((void (*)(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g, SiftPreaggGran *out)) sift_vtbl_f2_scope_host_pg[99])
#define sift_preagg_gran_read_view ((void (*)(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g, SiftPreaggGran *out)) sift_vtbl_f2_scope_host_pg[102])
extern void sift_preagg_gran_read_projected(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g, const struct SiftPreaggReadSpec *spec, SiftPreaggGran *out);
extern void sift_preagg_gran_read_projected_owned(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g, const struct SiftPreaggReadSpec *spec, SiftPreaggGran *out);
#define sift_preagg_dist_span_read ((uint8 *(*)(Relation rel, const SiftPreaggPart *pp, uint64 off, uint64 len)) sift_vtbl_f2_scope_host_pg[87])
#define sift_preagg_dist_read ((uint8 *(*)(Relation rel, const SiftPreaggPart *pp, const SiftPreaggDistRef *ref)) sift_vtbl_f2_scope_host_pg[86])
#define sift_preagg_gran_dist_read ((uint8 *(*)(Relation rel, const SiftPreaggGran *gran, const SiftPreaggDistRef *ref)) sift_vtbl_f2_scope_host_pg[96])
#define sift_preagg_gran_dist_batch_read ((void (*)(Relation rel, const SiftPreaggGran *gran, const SiftPreaggDistRef *const *refs, int n, const uint8 **out)) sift_vtbl_f2_scope_host_pg[95])
#include "col/f2/preagg/v2_compact.h"
#include "col/f2/meta.h"
#include "core/limits.h"
#include "core/sift.h"
#ifndef SIFT_COLTAG_WIDE_BLOB
#define SIFT_COLTAG_WIDE_BLOB		0xFE
#endif
typedef struct SiftCell
{
	bool		isnull;
	uint8		tag;			/* SIFT_COLTAG_*: a null cell whose value the column could not hold (0: a plain value or null) */
	int64		i;
	double		f;
	const char *s;
	uint32		slen;
	const char *xp;				/* the value of a null cell with a tag, as the column keeps it in its exception (NULL: none kept) */
	uint32		xplen;
} SiftCell;
typedef struct SiftPartSpec
{
	int			ncols;
	const SiftCellKind *kinds;
	int			nsort;
	const uint16 *sort_cols;
	uint8		sort_flags[SIFT_KEY_ORDER_MAX];	/* of each sort column: SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST; none: ascending, NULLs last */
	bool		sort_without_tid;
	bool		preagg;
	const struct SiftPreaggDecl *preagg_decl;	/* the cubes the user declared, NULL: chosen from the data */
	const uint8 *hints;			/* per column the SiftChunkHint, NULL: all automatic */
	const uint8 *scales;		/* per column the scale of SIFT_CHINT_NUM64 */
	const bool *key_leaf;		/* per column: the leaf of a top-level key of a jsonb document, whose chunks keep on which rows the key exists (SiftColIn.key_leaf); NULL: none */
	const bool *map_key;		/* per column: the `#key` leaf of a map (SiftRows.map_key); NULL: none */
	int			time_col;		/* 1 + the integer column of the time stride index, 0: none */
	int			time_cols[SIFT_MANIFEST_TIME_COLS];	/* 1 + the integer column of each time bound of the manifest (the date and timestamp columns, the key's first), 0: none */
	int			compress_alg;	/* the wrap of the chunks of a part, 0: none */
	const int16 *parent;
	const struct SiftF2KllCols *kll;	/* the columns whose quantile sketches a part of level 1 and up keeps (SEC_KLL), NULL: none */
	const uint8 *skip_decl;		/* per-column SIFT_SKIP_DECL_* bitmask declared via skip_index DDL, NULL: auto only */
	const SiftPartColIdentity *col_ids;	/* a sift_table: the attribute of each column, kept in the schema of the parts written (ncol_ids == ncols); NULL: a sift_col index */
	int			ncol_ids;
	const void *defaults;		/* a sift_table that has fast defaults or dropped columns: SEC_SCHEMA_DEFAULTS of the parts written, and its stamp (NULL: none) */
	uint64		defaults_len;
	uint32		defaults_stamp;
	uint64		gen;			/* the build of the spec in this backend (sift_part_spec_stamp): specs of one nonzero gen are the same; 0: unstamped */
} SiftPartSpec;
typedef struct SiftRowBuf
{
	int			ncols;
	SiftCellKind *kinds;
	int			n;
	int			max;
	uint64	   *tid;
	uint32	   *xmin;
	uint32	   *cmin;
	SubTransactionId *subxid;
	uint8	  (*keys)[SIFT_BOUND_BYTES];
	int64	  **i;
	double	  **f;
	const char ***s;			/* per column the strings of its rows */
	uint32	  **slen;
	bool	  **isnull;
	uint8	  **tag;
	const char ***xpay;			/* per column, once a value keeps its payload: the payload of each value */
	uint32	  **xplen;
	int16	   *parent;			/* of the spec; NULL when no column holds elements */
	int16		ngroups;		/* the columns of lengths (those that have elements), as groups[0 .. ngroups) ascending */
	int16	   *groups;
	int16	   *child_off;		/* [ngroups + 1]: the columns of elements of groups[i] are children[child_off[i] .. child_off[i + 1]), ascending */
	int16	   *children;
	uint32	  **estart;			/* per column of lengths: the first element of each row and, past the last row, the elements there are (so n + 1 entries) */
	uint32	   *nelem;
	uint32	   *ecap;
	bool		dropped_refs;
	uint64		mem_bytes;
	uint32		row_slot_bytes;	/* what a slot of the row arrays holds, counted into mem_bytes when the arrays grow */
	MemoryContext cx;
	SiftStrArena strs;			/* the strings of the rows: chunks of cx, not an allocation for each */
} SiftRowBuf;
static inline bool
sift_rowbuf_is_child(const SiftRowBuf *rb, int c)
{
	return rb->parent != NULL && rb->parent[c] >= 0;
}
static inline bool
sift_rowbuf_is_group(const SiftRowBuf *rb, int c)
{
	return rb->estart != NULL && rb->estart[c] != NULL;
}
typedef void (*SiftRowBufTopTagVisit) (const SiftRowBuf *rb, int col, int row, void *arg);
static inline void
sift_rowbuf_visit_top_tag(const SiftRowBuf *rb, uint8 tag, int r0, int r1, SiftRowBufTopTagVisit visit, void *arg)
{
	if (rb == NULL || rb->tag == NULL)
		return;
	r0 = Max(r0, 0);
	r1 = Min(r1, rb->n);
	for (int c = 0; c < rb->ncols; c++)
	{
		if (sift_rowbuf_is_child(rb, c) || rb->tag[c] == NULL)
			continue;
		for (int r = r0; r < r1; r++)
			if (rb->tag[c][r] == tag)
				visit(rb, c, r, arg);
	}
}
typedef void (*SiftRowBufWideVisit) (const SiftRowBuf *rb, int col, int row, const char *bytes, uint32 len, void *arg);
static inline void
sift_rowbuf_visit_wide(const SiftRowBuf *rb, int r0, int r1, SiftRowBufWideVisit visit, void *arg)
{
	if (rb == NULL || rb->tag == NULL || rb->xpay == NULL)
		return;
	r0 = Max(r0, 0);
	r1 = Min(r1, rb->n);
	for (int c = 0; c < rb->ncols; c++)
	{
		if (sift_rowbuf_is_child(rb, c) || rb->tag[c] == NULL || rb->xpay[c] == NULL)
			continue;
		for (int r = r0; r < r1; r++)
			if (rb->tag[c][r] == SIFT_COLTAG_WIDE_BLOB && rb->xpay[c][r] != NULL)
				visit(rb, c, r, rb->xpay[c][r], rb->xplen[c][r], arg);
	}
}
#define sift_rowbuf_new ((SiftRowBuf *(*)(const SiftPartSpec *spec)) sift_vtbl_f2_storage_host_pg[321])
extern void sift_rowbuf_add(SiftRowBuf *rb, uint64 tid, uint32 xmin, uint32 cmin, SubTransactionId subxid, const uint8 *key, const SiftCell *cells, const SiftCell *const *elem);
typedef struct SiftColRemap SiftColRemap;
#define sift_rowbuf_cell ((SiftCell (*)(const SiftRowBuf *rb, int c, int r)) sift_vtbl_f2_storage_host_pg[320])
#define sift_rowbuf_sort ((bool (*)(SiftRowBuf *rb, const SiftPartSpec *spec)) sift_vtbl_f2_storage_host_pg[322])
typedef struct SiftClusterGate
{
	uint32		probes;
	uint32		since;
	bool		moved;
} SiftClusterGate;
extern SiftRows sift_rowbuf_rows(SiftRowBuf *rb, SiftColIn *cols, const SiftPartSpec *spec);
#define ROWBUF_MAX_ROWS		(MaxAllocSize / SIFT_BOUND_BYTES)
#define ROWBUF_MAX_ELEMS	(MaxAllocSize / 8)
static inline int
sift_rowbuf_row_cap(void)
{
	return (int) sift_limit(rowbuf_rows, ROWBUF_MAX_ROWS);
}
static inline uint32
sift_rowbuf_elem_cap(void)
{
	return (uint32) sift_limit(rowbuf_elems, ROWBUF_MAX_ELEMS);
}
extern void sift_rowbuf_free(SiftRowBuf *rb);
#endif /* SIFT_PREAGG_V2_H */
