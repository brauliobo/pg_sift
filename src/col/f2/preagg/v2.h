/*
 * col/f2/preagg/v2.h - SEC_PREAGG version 2: the pre-aggregates of the granules of a part, kept as cubes.
 *
 * A cube groups the rows of every granule by 0 to 4 dimensions (an integer, or the code of a string in the dictionary of the part; a NULL key is a group of its own) and keeps, for each group, its
 * row count, up to 8 measures (the exact count, sum, least and greatest of an integer or a scaled numeric; the compensated sum, least and greatest of a float with the flags of its NaN and its
 * infinities) and, for up to 4 columns, the exact set of their distinct values. The section holds up to 16 cubes: the one of no dimension, the one of all the dimensions the part is read by, and
 * one for each of them alone, so a query that groups by a subset of the dimensions or tests one of them finds a cube to add up. A granule with more groups than a cube may hold, whose
 * columns carry a value the cube cannot keep (an exception), or whose per-fact rollup cells would not fold its facts (v2.c), has no cells in that cube (cell_first[g] == cell_first[g + 1]): the reader scans that granule and no other.
 *
 * Layout: SiftPreaggSecHdr, SiftPreaggCubeDesc[ncubes] at cubes_off, then for each cube uint32 cell_first[ngranules + 1] at gran_dir_off and the cells at cells_off, each cell a
 * SiftPreaggGroupHdr, measures, optional bins and per-fact data, and the distinct references. Version 3 places the sketch specs between the granule directory and the cells, and puts
 * the sketch references before the distinct references in each cell. Both kinds of references address the stream at dist_off. The other offsets are from the start of the section.
 */
#ifndef SIFT_PREAGG_V2_H
#define SIFT_PREAGG_V2_H

#include <math.h>

#include "core/calendar.h"
#include "core/nan_fold.h"
#include "core/hash.h"
#include "core/int128.h"
#include "core/host.h"

#include "col/granule/granule.h"

#define SIFT_PREAGG_MAGIC		UINT32_C(0x32474150)	/* "PAG2" */
/*
 * On-disk wire versions for PAG2:
 *   v2..v4 (legacy): SiftPreaggCubeDescV2 (88 B, 4 dims / 8 meas / 4 dist) + SiftPreaggGroupHdrV2 (48 B, uint8 dim_null_mask), gran_dir holds cell indices.
 *   v5..v7 (compact widened): SiftPreaggCubeDesc (152 B, 16 dims / 16 meas / 8 dist) + compact variable-width cells (v2_compact.h), gran_dir holds byte offsets.
 *   v8 (SoA columnar blocks): SiftPreaggCubeDesc (152 B) + adaptive 512..2048-cell SoA blocks with zone maps, per-stream codecs & CRC32C (v2_soa.h); tiny granules stay compact row.
 *   v9 (SoA sparse-entity seek): SiftPreaggCubeDesc (152 B) + 64-cell micro-blocks with per-block 64-bit lead-key Bloom and delta-varint sparse seek directory (SIFT_F25_PAG2_SEEK).
 * Any future change to a persisted PAG2 struct size MUST bump the wire version and keep the legacy decoder intact.
 */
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
#define SIFT_PREAGG_V2_MAX_SKETCHES SIFT_PREAGG_V2_MAX_MEAS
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

static inline bool
sift_preagg_version_has_sketches(uint16 version)
{
	return (version >= SIFT_PREAGG_V2_SKETCH_VERSION && version <= SIFT_PREAGG_V2_PACKED_VERSION) ||
		version >= SIFT_PREAGG_SKETCH_VERSION;
}
#define SIFT_PREAGG_MAX_OFF		PG_UINT32_MAX
#define SIFT_DERIVED_LEAF_BASE 0xFF00
#define SIFT_DERIVED_LEAF(i) (SIFT_DERIVED_LEAF_BASE + (i))

#define SIFT_PAG_HAS_FLOAT		(UINT32_C(1) << 0)
#define SIFT_PAG_HAS_DISTINCT	(UINT32_C(1) << 1)
#define SIFT_PAG_HAS_MULTIKEY	(UINT32_C(1) << 2)
#define SIFT_PAG_HAS_PACKED_DIST	(UINT32_C(1) << 3)
/* SiftPreaggGranNulls[ncubes][ngranules] follows the cube descriptors */
#define SIFT_PAG_HAS_DIM_NULLS	(UINT32_C(1) << 4)
/* High bit of SiftPreaggGranNulls.n records whether a group with dim_null_mask == 0 was seen */
#define SIFT_PAG_HAS_DIM_NULLS_ZERO (UINT32_C(1) << 5)
/* SiftPreaggGranNulls.pat[1] holds the bitwise OR of dim_null_mask across all non-empty cells */
#define SIFT_PAG_HAS_DIM_NULLS_ANY	(UINT32_C(1) << 6)
#define SIFT_PAG_NULL_PATTERNS	3
#define SIFT_PAG_NULLS_HAS_ZERO	UINT16_C(0x8000)
#define SIFT_PAG_NULLS_OVERFLOW	UINT16_C(0x7FFF)

/* The distinct non-zero dim_null_mask values of a granule; low 15 bits = count (SIFT_PAG_NULLS_OVERFLOW: > 3) */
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

/* Wire v2..v7: 32 B section header; bump wire version before changing layout. */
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

static inline bool
sift_preagg_dict_dim(SiftPreaggDimKind kind)
{
	return kind == SIFT_PDIM_DICT32 || kind == SIFT_PDIM_IMAGE32;
}

#define SIFT_PAG_DAY_US SIFT_DATEBIN_DAY

static inline bool
sift_preagg_trunc_is_date(SiftPreaggDimKind kind)
{
	return kind >= SIFT_PDIM_DATE_DAY && kind <= SIFT_PDIM_DATE_YEAR;
}

static inline int64
sift_preagg_trunc_stride(SiftPreaggDimKind kind)
{
	static const int64 strides[] = {SIFT_DATEBIN_DAY, SIFT_DATEBIN_MONTH, SIFT_DATEBIN_MINUTE,
		SIFT_DATEBIN_HOUR, SIFT_DATEBIN_WEEK, SIFT_DATEBIN_QUARTER, SIFT_DATEBIN_YEAR};

	return kind >= SIFT_PDIM_TS_DAY && kind <= SIFT_PDIM_DATE_YEAR ?
		strides[(kind - SIFT_PDIM_TS_DAY) % lengthof(strides)] : 0;
}

static inline bool
sift_preagg_trunc_refines(int64 source, int64 target)
{
	if (source == target)
		return true;
	if (source > 0 && target > 0)
		return target % source == 0;
	if (source > 0)
		return SIFT_DATEBIN_DAY % source == 0;
	return (source == SIFT_DATEBIN_MONTH && (target == SIFT_DATEBIN_QUARTER || target == SIFT_DATEBIN_YEAR)) ||
		(source == SIFT_DATEBIN_QUARTER && target == SIFT_DATEBIN_YEAR);
}

static inline bool
sift_preagg_trunc_value(SiftPreaggDimKind kind, int64 raw, int64 *out)
{
	return (kind < SIFT_PDIM_DATE_DAY || sift_calendar_date_timestamp(raw, &raw)) &&
		sift_calendar_trunc(raw, sift_preagg_trunc_stride(kind), out);
}

static inline bool
sift_preagg_trunc_aligned(SiftPreaggDimKind kind, int64 raw)
{
	int64		ts = raw,
				trunc;

	if (sift_preagg_trunc_is_date(kind))
	{
		if (!sift_calendar_date_timestamp(raw, &ts))
			return false;
	}
	return sift_ts_finite(ts) && sift_calendar_trunc(ts, sift_preagg_trunc_stride(kind), &trunc) && trunc == ts;
}

#define SIFT_PAG_MONTH_DAY_MIN	(-2451000)
#define SIFT_PAG_MONTH_DAY_MAX	106751000

typedef enum SiftPreaggMeasKind
{
	SIFT_PMEAS_INT64 = 1,		/* exact 128-bit sum, int64 least and greatest */
	SIFT_PMEAS_NUM64 = 2,		/* a scaled numeric: the same, with the scale */
	SIFT_PMEAS_F4 = 3,			/* float4: a float8 compensated sum and the flags of NaN and infinities */
	SIFT_PMEAS_F8 = 4			/* float8: the same */
} SiftPreaggMeasKind;

#define SIFT_PCUBE_NULL_GROUPS	(UINT8_C(1) << 0)	/* some group of the cube has a NULL dimension */
/*
 * A map cube has the map's dictionary-coded `#key` dimension and measures from the same map. A granule with an unheld document or member has no cells.
 * With a leading row dimension, a cell whose map-key dimension is NULL holds the number of rows in its group, including rows without members.
 */
#define SIFT_PCUBE_ELEMENTS		(UINT8_C(1) << 1)
/*
 * A cube of SIFT_PCUBE_ELEMENTS whose dimension is a string leaf of an array of objects or of strings (a column of the rows): its measures are the numeric leaves of the same array. A granule has cells
 * only when no leaf of the array holds a value of another kind in it (a JSON null is a NULL), so whichever of them a statement declares, it reads what the cells count.
 */
#define SIFT_PCUBE_LIST			(UINT8_C(1) << 2)
/*
 * A list cube that also keeps per-fact accumulators per cell: fact_count (distinct rows contributing >=1 element to the cell), per-measure float8 stats of per-fact AVG, and (when bin_meas != 0)
 * five disjoint bins of per-fact AVG around bin_cut[0..1]. Map cubes have unique keys per row so their element accumulators are already per-fact.
 */
#define SIFT_PCUBE_PER_FACT		(UINT8_C(1) << 3)
#define SIFT_PCUBE_ELEM_ENUM	(UINT8_C(1) << 4)	/* SIFT_PCUBE_PER_FACT cell also keeps SiftPreaggElemEnum for enum_leaf */
#define SIFT_PCUBE_ELEM_ENUM_NN (UINT8_C(1) << 5)
/*
 * A per_fact rollup of cube 0 (its dimensions but the last element ones) that does not store a cell whose group holds a
 * single cell of cube 0 in the granule: readers take that cell with the dropped dimensions cleared (rollup_elide.c)
 */
#define SIFT_PCUBE_ROLLUP_ELIDED (UINT8_C(1) << 6)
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

/* Legacy PAG2 wire v2..v4 cube descriptor (88 B). */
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

/* Wire v2..v4: 88 B legacy cube descriptor. */
StaticAssertDecl(sizeof(SiftPreaggCubeDescV2) == 88, "SiftPreaggCubeDescV2 must be 88 bytes (PAG2 wire v2..v4)");

/* Widened PAG2 wire v5..v7 cube descriptor (152 B). */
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

/* Wire v5..v7: 152 B widened cube descriptor; bump wire version before changing layout. */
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

static inline void
sift_preagg_cube_desc_unpack(uint16 version, const void *raw, SiftPreaggCubeDesc *out)
{
	SiftPreaggCubeDescV2 v2;

	if (!sift_preagg_version_is_legacy(version))
	{
		memcpy(out, raw, sizeof(*out));
		return;
	}
	memcpy(&v2, raw, sizeof(v2));
	memset(out, 0, sizeof(*out));
	out->ndims = v2.ndims;
	out->nmeasures = v2.nmeasures;
	out->ndistinct = v2.ndistinct;
	out->flags = v2.flags;
	out->gran_dir_off = v2.gran_dir_off;
	out->cells_off = v2.cells_off;
	memcpy(out->dim_leaf, v2.dim_leaf, sizeof(v2.dim_leaf));
	memcpy(out->dim_kind, v2.dim_kind, sizeof(v2.dim_kind));
	memcpy(out->meas_kind, v2.meas_kind, sizeof(v2.meas_kind));
	memcpy(out->meas_leaf, v2.meas_leaf, sizeof(v2.meas_leaf));
	memcpy(out->dist_leaf, v2.dist_leaf, sizeof(v2.dist_leaf));
	out->max_groups_per_gran = v2.max_groups_per_gran;
	out->bin_meas = v2.bin_meas;
	out->nsketches = v2.nsketches;
	out->enum_leaf = v2.enum_leaf;
	out->bin_cut[0] = v2.bin_cut[0];
	out->bin_cut[1] = v2.bin_cut[1];
}

static inline uint64
sift_pag_sketches_offset(const SiftPreaggCubeDesc *cd, uint32 ngranules)
{
	return cd->gran_dir_off + MAXALIGN(((uint64) ngranules + 1) * sizeof(uint32));
}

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

/* Wire 3..4, 6..7: 8 B sketch spec; bump wire version before changing layout. */
StaticAssertDecl(sizeof(SiftPreaggSketchSpec) == 8, "SiftPreaggSketchSpec must be 8 bytes (PAG2 wire v3+)");

typedef struct SiftPreaggSketchRef
{
	uint32		off;
	uint32		len;
} SiftPreaggSketchRef;

/* Wire 3..4, 6..7: 8 B sketch ref; bump wire version before changing layout. */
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

/* Legacy PAG2 wire v2..v4 cell group header (48 B, uint8 dim_null_mask, 4 keys). */
typedef struct SiftPreaggGroupHdrV2
{
	uint64		row_count;
	uint8		dim_null_mask;
	uint8		flags;
	uint16		pad;
	uint32		pad2;
	int64		keys[SIFT_PREAGG_V2_MAX_DIMS];
} SiftPreaggGroupHdrV2;

/* Wire v2..v4: 48 B legacy cell group header. */
StaticAssertDecl(sizeof(SiftPreaggGroupHdrV2) == 48, "SiftPreaggGroupHdrV2 must be 48 bytes (PAG2 wire v2..v4)");

/* Widened PAG2 wire v5..v7 cell group header (144 B, uint16 dim_null_mask, 16 keys). */
typedef struct SiftPreaggGroupHdr
{
	uint64		row_count;		/* count(*) of the group, rows with a NULL measure included */
	uint16		dim_null_mask;	/* bit d: dimension d is NULL */
	uint8		flags;			/* SIFT_PGRP_* */
	uint8		pad;
	uint32		pad2;
	int64		keys[SIFT_PREAGG_MAX_DIMS];	/* the unused and the NULL ones 0; a string is the zero-extended code */
} SiftPreaggGroupHdr;

/* Wire v5..v7: 144 B widened cell group header; bump wire version before changing layout. */
StaticAssertDecl(sizeof(SiftPreaggGroupHdr) == 144, "SiftPreaggGroupHdr must be 144 bytes (PAG2 wire v5..v7)");

static inline void
sift_preagg_group_hdr_unpack(uint16 version, const void *raw, SiftPreaggGroupHdr *out)
{
	if (!sift_preagg_version_is_legacy(version))
	{
		memcpy(out, raw, sizeof(*out));
		return;
	}
	SiftPreaggGroupHdrV2 v2;

	memcpy(&v2, raw, sizeof(v2));
	*out = (SiftPreaggGroupHdr) {
		.row_count = v2.row_count,
		.dim_null_mask = v2.dim_null_mask,
		.flags = v2.flags,
	};
	memcpy(out->keys, v2.keys, sizeof(v2.keys));
}

#define SIFT_PDIST_EMPTY		0
#define SIFT_PDIST_DICT_BM		1	/* a bitmap over the codes [0, n) of the dictionary of the part */
#define SIFT_PDIST_U32_LIST		2	/* the codes, ascending */
#define SIFT_PDIST_I64_LIST		3	/* the values, ascending, followed by 2-bit saturating multiplicities (1, 2, >= 3) */
#define SIFT_PDIST_OVERFLOW		4	/* more than the granule's budget: the reader scans the granule */
#define SIFT_PDIST_I64_DELTA		5
#define SIFT_PDIST_I64_FIXED		6
#define SIFT_PDIST_INLINE_I64		7	/* single int32 value inline in ref->off, len = 0, count = mult (1..3) */
#define SIFT_PDIST_INLINE_U32		8	/* single dict code inline in ref->off, len = 0, count = 1 */
#define SIFT_PDIST_I64_DELTA_C		9	/* compact small/packed integer set: 1-byte hdr + optional varint(n) + delta/fixed + optional 2-bit mult */
#define SIFT_PDIST_I64_COUNTED		10	/* the header of SIFT_PDIST_I64_DELTA_C, then each value (delta/fixed) followed by its exact multiplicity (varint) */
#define SIFT_PDIST_MODE_MASK	UINT8_C(0x0F)
#define SIFT_PDIST_SAT_TOUCHED	UINT8_C(0x40)	/* in-memory flag on mode: a saturated (>= 3) entry was subtracted */
#define SIFT_PDIST_PATCHED		UINT8_C(0x80)	/* in-memory flag on mode: bytes live in SiftPreaggGran.dist */

/* A signed 128-bit sum as its low and high words */
static inline void
sift_pag_sum_add(uint64 *lo, int64 *hi, int64 v)
{
	*hi += (int64) (*lo + (uint64) v < *lo) + (v < 0 ? -1 : 0);
	*lo += (uint64) v;
}

/* The NaN min and max give of a float measure with SIFT_PM_HAS_NAN: the last one met, as it is (cells written before it held the sum of the other values: the quiet NaN) */
static inline double
sift_pm_nan(const SiftPreaggMeasure *pm)
{
	return isnan(pm->u.f.sum_hi) ? pm->u.f.sum_hi : NAN;
}

/* The sum of a float measure with SIFT_PM_HAS_NAN: the NaN the server's float8pl or float4pl leaves of the NaNs met (sift_nan_fold) in sum_lo, a lone one as it is, else quiet */
static inline double
sift_pm_nan_sum(const SiftPreaggMeasure *pm)
{
	const double nan = isnan(pm->u.f.sum_lo) ? pm->u.f.sum_lo : sift_pm_nan(pm);

	return pm->count_nonnull == 1 ? nan : sift_f8_quiet(nan);
}

/*
 * The mean of a float measure with SIFT_PM_HAS_NAN: the NaN the running sum of the server's float8_accum or float4_accum leaves of the NaNs met, quiet. max_f holds it, as the greatest value
 * of the measure is NaN; cells written before it hold a number there and give the sum's.
 */
static inline double
sift_pm_nan_avg(const SiftPreaggMeasure *pm)
{
	return sift_f8_quiet(isnan(pm->u.f.max_f) ? pm->u.f.max_f : sift_pm_nan_sum(pm));
}

/*
 * The n-th float of one fact (the elements of a row in a group of a cube of SIFT_PCUBE_PER_FACT) added to their compensated sum, an infinity in the flags apart; a NaN is the sum from there on, of
 * several the one the mean's addition op leaves (sift_nan_fold). Finite values whose
 * sum leaves the range of a double are kept as their running mean from there on (SIFT_PM_SUM_OVERFLOW), which stays finite.
 */
static inline void
sift_pag_fact_add_f8(double *sum, double *comp, uint32 *flags, uint32 n, double v, SiftNanOp op)
{
	double		t;

	if (isnan(v))
	{
		*sum = (*flags & SIFT_PM_HAS_NAN) ? sift_nan_fold(op, *sum, v) : v;
		*flags |= SIFT_PM_HAS_NAN;
	}
	else if (*flags & SIFT_PM_HAS_NAN)
		return;
	else if (isinf(v))
		*flags |= v > 0 ? SIFT_PM_HAS_PINF : SIFT_PM_HAS_NINF;
	else if (*flags & SIFT_PM_SUM_OVERFLOW)
		*sum += v / n - *sum / n;
	else if (isfinite(t = *sum + v))
	{
		*comp += fabs(*sum) >= fabs(v) ? (*sum - t) + v : (v - t) + *sum;
		*sum = t;
	}
	else
	{
		const double mean = *sum / (n - 1) + *comp / (n - 1);

		*sum = mean + (v / n - mean / n);
		*comp = 0;
		*flags |= SIFT_PM_SUM_OVERFLOW;
	}
}

/* The mean of the n floats of one fact */
static inline double
sift_pag_fact_mean_f8(double sum, double comp, uint32 flags, uint32 n)
{
	if (flags & SIFT_PM_HAS_NAN)
		return sift_f8_quiet(sum);
	if ((flags & SIFT_PM_HAS_PINF) && (flags & SIFT_PM_HAS_NINF))
		return sift_f8_inf_nan();
	if (flags & (SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF))
		return flags & SIFT_PM_HAS_PINF ? INFINITY : -INFINITY;
	return flags & SIFT_PM_SUM_OVERFLOW ? sum : sum / n + comp / n;
}

/* The per-measure sums of one fact, whose mean a per-fact cube adds as one value */
typedef struct SiftPagFacts
{
	uint32		cnt[SIFT_PREAGG_MAX_MEAS];
	uint32		flags[SIFT_PREAGG_MAX_MEAS];
	double		fsum[SIFT_PREAGG_MAX_MEAS];
	double		fcomp[SIFT_PREAGG_MAX_MEAS];
	uint64		isum_lo[SIFT_PREAGG_MAX_MEAS];
	int64		isum_hi[SIFT_PREAGG_MAX_MEAS];
} SiftPagFacts;

static inline double
sift_pag_facts_mean(const SiftPagFacts *f, int m, bool fkind)
{
	if (fkind)
		return sift_pag_fact_mean_f8(f->fsum[m], f->fcomp[m], f->flags[m], f->cnt[m]);
	return (double) sift_i128_from_parts(f->isum_hi[m], f->isum_lo[m]) / (double) f->cnt[m];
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

static inline bool
sift_pag_dist_integer(uint8 mode)
{
	return mode == SIFT_PDIST_I64_LIST || mode == SIFT_PDIST_I64_DELTA || mode == SIFT_PDIST_I64_FIXED ||
		mode == SIFT_PDIST_INLINE_I64 || mode == SIFT_PDIST_I64_DELTA_C || mode == SIFT_PDIST_I64_COUNTED;
}

static inline bool
sift_pag_dist_inline(uint8 mode)
{
	return mode == SIFT_PDIST_INLINE_I64 || mode == SIFT_PDIST_INLINE_U32;
}

/*
 * The values of the bin measure of a cell in five disjoint bins, by the comparison of PostgreSQL (a NaN above every number): < c0, = c0, between c0 and c1, = c1, > c1. The elements of the cell
 * whose value is NULL are row_count less the five.
 */
#define SIFT_PAG_NBINS			5

typedef struct SiftPreaggBins
{
	uint32		n[SIFT_PAG_NBINS];
	uint32		pad;
} SiftPreaggBins;

StaticAssertDecl(sizeof(SiftPreaggBins) == 24, "SiftPreaggBins must be 24 bytes");

/* The bin of a value of the measure: a NaN is above c1 */
static inline int
sift_pag_bin_f8(const double *cut, double v)
{
	return isnan(v) || v > cut[1] ? 4 : v == cut[1] ? 3 : v > cut[0] ? 2 : v == cut[0] ? 1 : 0;
}

static inline int
sift_pag_bin_i64(const double *cut, int64 v)
{
	const int64 c0 = (int64) cut[0],
				c1 = (int64) cut[1];

	return v > c1 ? 4 : v == c1 ? 3 : v > c0 ? 2 : v == c0 ? 1 : 0;
}

/* The midpoint of the cuts, strictly between them for cuts that are not adjacent doubles */
static inline double
sift_pag_bin_mid(const double *cut)
{
	return cut[0] / 2 + cut[1] / 2;
}

/* A value of bin b that each comparison with a cut takes as it takes every value of the bin (bin 2 of a float measure: when sift_pag_bin_mid is between the cuts) */
static inline double
sift_pag_bin_rep_f8(const double *cut, int b)
{
	return b == 0 ? -INFINITY : b == 1 ? cut[0] : b == 2 ? sift_pag_bin_mid(cut) : b == 3 ? cut[1] : INFINITY;
}

/* Of an integer measure: bin 2 holds no value when the cuts are adjacent integers */
static inline int64
sift_pag_bin_rep_i64(const double *cut, int b)
{
	const int64 c0 = (int64) cut[0],
				c1 = (int64) cut[1];

	return b == 0 ? c0 - 1 : b == 1 ? c0 : b == 2 ? c0 + 1 : b == 3 ? c1 : c1 + 1;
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

#include "col/f2/preagg/v2_compat.h"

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

#include "col/f2/preagg/v2_compact.h"

/* ---- writing ---- */

#define SIFT_PREAGG_MAX_RLEAVES	16	/* the leaves of the elements a rollup declares, dimensions or measures */
#define SIFT_PAG_DECLARED_GROUPS	4096	/* the most cells a declared cube has in a granule */

/*
 * The cubes the user declared with preagg = 'cube(dimension: measure, ...; dimension ...)': the leaves of the dimensions and the measures (those of every entry together). A part that has a declaration
 * keeps a cube of no dimension, one for each declared dimension it can hold (an integer, or a string it has a dictionary of) and one of them all when their groups fit, each with the declared
 * measures (the numeric columns when none is declared) and the distinct sets named by distinct(leaf, ...). A rollup(dimension, ...: measure, ...) declares the leaves of the elements of a list the same way: the list
 * keeps a cube of each of its declared dimensions and one of them all when their groups fit, with its declared measures (its numeric leaves when none is declared).
 */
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
/*
 * The option preagg read: NULL when it is valid, else why not. decl is what it declares (ndims 0: nothing, the cubes are chosen from the data), off whether it is 'off'. A column that is not a leaf of the
 * schema is an error when strict and left out otherwise; no schema: the syntax alone is checked.
 */
extern const char *sift_preagg_decl_parse(const char *opt, const struct SiftColSchema *schema, bool strict, SiftPreaggDecl *decl, bool *off);
/*
 * The option buckets ('leaf: [c0, c1]; ...', a leaf of the elements of a map or a list, metrics.* or items[].weight) into decl: NULL when it is valid, else why not. A name that is no element leaf
 * is an error when strict and left out otherwise; no schema: the syntax alone is checked.
 */
extern const char *sift_preagg_cuts_parse(const char **at, double cut[2]);
extern const char *sift_preagg_buckets_parse(const char *opt, const struct SiftColSchema *schema, bool strict, SiftPreaggDecl *decl);
/* The option declares something of the parts: cubes, rollups or buckets */
extern bool sift_preagg_decl_any(const SiftPreaggDecl *decl);
extern bool sift_preagg_decl_distinct(const SiftPreaggDecl *decl, int leaf);
extern bool sift_preagg_decl_dim(const SiftPreaggDecl *decl, int leaf);

struct SiftColDef;
extern const char *sift_preagg_bucket_check(const struct SiftColDef *d, const char *name, const double *cut);

/* The cubes a part is written with: the columns of the rows it holds (a declaration of the rows, else chosen from the data) */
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

/* Parts sharing a plan reuse its cubes when their columns hold them. */
extern void sift_preagg_basic_plan(int ncols, SiftPreaggPlan *plan);
extern bool sift_preagg_v2_plan(const SiftRows *rows, const SiftDictEnc *const *dicts, const int *gstart, int ng, SiftPreaggPlan *plan);

typedef struct SiftPreaggBuild SiftPreaggBuild;

/*
 * The cells and sets of all the granules may take SIFT_PAG_BUDGET_PERCENT of the bytes of the granules written so far and the slack more: a granule that would go over is left out of the cube it does not fit. The cubes of the members of the maps have a budget of their own; the declared cubes (sift_preagg_cube_declared) have none.
 * A part is granted SIFT_PAG_BUDGET_SLACK; the outputs of a compaction the share of it their live rows are of their partition's, so that a partition rewritten in pieces holds the slack once.
 */
#define SIFT_PAG_BUDGET_PERCENT	4
#define SIFT_PAG_BUDGET_SLACK	65536
#define SIFT_PAG_EXPLICIT_PCT	50
#define SIFT_PAG_EXPLICIT_SLACK	(UINT64_C(16) << 20)
#define SIFT_PAG_AGG_CAP		(UINT64_C(64) << 20)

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

static inline void
sift_preagg_budget_add_granule(SiftPreaggBudget *b, uint64 bytes, uint32 nrows, int ncols)
{
	b->data += Max(bytes, (uint64) nrows * sizeof(int64));
	b->elem_data += Max(bytes, (uint64) nrows * (uint64) Max(ncols, 1) * sizeof(int32));
}

static inline bool
sift_preagg_v2_fits(const SiftPreaggBudget *b, bool elements, uint64 bytes)
{
	const uint64 data = elements ? Max(b->data, b->elem_data) : b->data;

	return b->used[elements] + bytes <= data / 100 * SIFT_PAG_BUDGET_PERCENT + b->slack &&
		b->used[0] + b->used[1] + b->used_exempt + bytes <= SIFT_PAG_AGG_CAP;
}

static inline bool
sift_preagg_v2_exempt_fits(const SiftPreaggBudget *b, uint64 add_bytes)
{
	uint64		cap = Max(SIFT_PAG_EXPLICIT_SLACK, b->data / 100 * SIFT_PAG_EXPLICIT_PCT);

	cap = Min(cap, SIFT_PAG_AGG_CAP);
	if (b->cap != 0)
		cap = Min(cap, b->cap);
	return b->used_exempt + add_bytes <= cap;
}

static inline void
sift_preagg_budget_use(SiftPreaggBudget *b, bool exempt, bool elements, uint64 bytes)
{
	if (exempt)
		b->used_exempt += bytes;
	else
		b->used[elements] += bytes;
}

/*
 * The parts a compaction cuts its output into where its memory filled share one plan and one budget, as the part they would be if written whole: their cubes stay the same, so a join of
 * them keeps its section, and the slack is granted once
 */
typedef struct SiftPreaggShare
{
	bool		planned;
	SiftPreaggPlan plan;
	SiftPreaggBudget budget;
} SiftPreaggShare;

/* budget: the one the part shares with the parts written before it (NULL: its own) */
extern SiftPreaggBuild *sift_preagg_v2_begin(const SiftPreaggPlan *plan, uint32 ngranules, SiftPreaggBudget *budget);
/* Grow the per-cube granule directory capacity when a streaming part exceeds its initial granule estimate. */
extern void sift_preagg_v2_grow(SiftPreaggBuild *b, uint32 new_ng);
extern void sift_preagg_v2_skip_granule(SiftPreaggBuild *b, uint32 g);
/* Keep the cells of each complete granule compressed until finish, so that the build holds the cells of one granule as they are built */
extern void sift_preagg_v2_stage_granules(SiftPreaggBuild *b);
/* At finish, the codes of the dimension leaves [base, base + n) map through rank[i] (nrank[i] codes) and the leaves become SIFT_DERIVED_LEAF(i); rank stays allocated until then */
extern void sift_preagg_v2_rank_leaves(SiftPreaggBuild *b, int base, int n, uint32 *const *rank, const uint32 *nrank);
/* The granule g: its columns (nrows rows), the dictionaries of the part per column and its bytes. True when every cube holds it; false when one left it out (the caller marks SIFT_GDESC_PREAGG_SKIP) */
extern bool sift_preagg_v2_add_selected(SiftPreaggBuild *b, uint32 g, const SiftColIn *cols, int nrows,
									   const SiftDictEnc *const *dicts, const bool *selected, uint64 granule_bytes);

extern bool sift_preagg_v2_add_granule(SiftPreaggBuild *b, uint32 g, const SiftColIn *cols, int nrows, const SiftDictEnc *const *dicts, uint64 granule_bytes);
/* The section, palloc'd in the context the build was begun in */
extern void *sift_preagg_v2_finish(SiftPreaggBuild *b, uint64 *len);
/* The same for the first ng granules of a build whose directory was grown ahead of them (a streamed part): the section is of ng granules, not of the capacity */
extern void *sift_preagg_v2_finish_ng(SiftPreaggBuild *b, uint32 ng, uint64 *len);
extern const uint64 *sift_preagg_v2_cube_elems(const SiftPreaggBuild *b);
extern uint64 sift_preagg_v2_member_rows(const SiftPreaggBuild *b);

/* The bytes of a section from its parts: the cubes (their offsets are made here), first[k] the cell_first of cube k, the cells of each cube and the stream of the sets of distinct values */
extern void *sift_preagg_v2_assemble(int ncubes, const SiftPreaggCubeDesc *cube,
									 const SiftPreaggSketchSpec (*sketches)[SIFT_PREAGG_MAX_SKETCHES], uint32 ng, uint32 flags,
									 uint32 *const *first, const SiftPartBuf *cells, const SiftPartBuf *dist,
									 uint64 *len);
/* The same from cubes already packed granule by granule (wdir[k][g + 1] the end of granule g in packed[k], SoA when use_soa); frees packed, wdir and nulls */
extern void *sift_preagg_v2_assemble_packed(int ncubes, const SiftPreaggCubeDesc *cube,
											const SiftPreaggSketchSpec (*sketches)[SIFT_PREAGG_MAX_SKETCHES], uint32 ng, uint32 flags,
											bool use_soa, uint32 *const *wdir, SiftPartBuf *packed, SiftPreaggGranNulls *nulls,
											const SiftPartBuf *dist, uint64 *len);
extern void sift_preagg_gran_nulls_add(SiftPreaggGranNulls *out, uint16 mask);
extern void sift_preagg_cube_nulls(const SiftPreaggCubeDesc *cd, const char *cells, uint32 n, SiftPreaggGranNulls *out);

extern bool sift_preagg_copy_sketches(const SiftPreaggCubeDesc *cd, SiftPreaggGroupHdr *group, const char *sec,
									  uint64 len, SiftPartBuf *data);
extern bool sift_preagg_same_cube(const SiftPreaggCubeDesc *a, const SiftPreaggCubeDesc *b);
extern bool sift_preagg_rollup_elidable(const SiftPreaggCubeDesc *full, const SiftPreaggCubeDesc *cd);
extern bool sift_preagg_rollup_elide(const SiftPreaggCubeDesc *full, const uint32 *ffirst, const SiftPartBuf *fcells,
									 const SiftPreaggCubeDesc *cd, const uint32 *first, const SiftPartBuf *cells, uint32 ng,
									 const SiftPartBuf *dist, SiftPartBuf *out, uint32 *out_first);
extern uint32 sift_preagg_rollup_fill(const SiftPreaggCubeDesc *cd, const char *full, uint32 nfull,
									  const char *stored, uint32 nstored, char *out);

/* ---- joining ---- */

struct SiftPart;
/* The section of the parts joined end to end (dir: the granules of the joined part; decl: what the option preagg declares, NULL: nothing), or NULL when their cubes are not the same */
/* Whether the cells and sets of a section of ng granules assemble: ncells, the cells of the cube that grew, fit 32 bits and no offset passes preagg_off_max */
extern bool sift_preagg_v2_cells_fit(int ncubes, const SiftPreaggCubeDesc *cube, uint32 ng, const SiftPartBuf *cells, const SiftPartBuf *dist, uint64 ncells);
/* The same from the bytes of the cells of each cube */
extern bool sift_preagg_v2_bytes_fit(int ncubes, const SiftPreaggCubeDesc *cube, uint32 ng, const uint64 *cell_bytes, uint64 dist_len, uint64 ncells);
extern void *sift_preagg_v2_join(Relation rel, struct SiftPart *const *src, int n, SiftGranuleDesc *dir, const SiftPreaggDecl *decl, uint64 *len);
/* The cube is one decl declares (decl NULL: none is): a cube of the rows when the rows are declared, or a cube of the elements of a list whose dimensions the rollup names */
extern bool sift_preagg_cube_declared(const SiftPreaggDecl *decl, const SiftPreaggCubeDesc *cd);

#include "col/f2/preagg/v2_read.h"

#endif							/* SIFT_PREAGG_V2_H */
