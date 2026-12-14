#ifndef SIFT_PART_TAGS_H
#define SIFT_PART_TAGS_H

typedef enum SiftSectionTag
{
	SEC_SCHEMA = 0x0001,
	SEC_GRANULE_DIR = 0x0002,
	SEC_GRANULES = 0x0003,
	SEC_DICTS = 0x0004,

	SEC_VERS = 0x0100,
	SEC_TID_INDEX = 0x0101,
	SEC_DELVEC = 0x0102,
	SEC_TID_HASH = 0x0103,		/* O(1) ctid -> (granule, row) hash directory for key-ordered parts */
	SEC_ROW_PACK = 0x0104,		/* 64-row LZ4 PAX micro-blocks for sub-10us sift_table point fetch */
	SEC_TID_OFFSETS = 0x0105,	/* uint32 per granule: the end of its _tid chunk in the record, so one read takes the header and the chunk */
	SEC_GRANULE_TSTRIDE = 0x0110,	/* 256-row SiftTimeStride[] per granule */
	SEC_VARIANT_EXC = 0x0111,	/* the (granule, column) pairs that keep an exception stream */
	SEC_WIDE_STREAMS = 0x0112,	/* Format 2.1 wide per-column direct stream metadata */
	SEC_DYN_JSONB = 0x0113,		/* Format 2.1 dynamic per-part JSONB subcolumn directory & residual */

	SEC_ZONES = 0x0200,
	SEC_PREAGG = 0x0201,
	SEC_PREAGG_SUPER = 0x0202,
	SEC_PREAGG_ROLLUP = 0x0203,
	SEC_PREAGG_EXCEPT = 0x0204,
	SEC_SETS = 0x0205,
	SEC_HLL = 0x0206,
	SEC_KTAB = 0x0207,
	SEC_RUNS = 0x0208,
	SEC_POINT = 0x0209,
	/* 0x020A is retired and never written */
	SEC_SKIP_INDEX = 0x020B,	/* per-granule skipping indexes */
	SEC_KLL = 0x020C,			/* quantile sketches */
	SEC_KEY_MARKS = 0x020D,		/* the first and the last key of each granule, as the order preserving image of the key (col/f2/key/marks.h, "KMRK"); optional */
	SEC_COL_STATS = 0x020E,		/* the bytes, the distinct estimate and the dominant encoding of each column, which seed the order of the filters ("CSTA"); optional */

	SEC_RANGE_ZONES = 0x020F,	/* optional bound zones for sift_table range columns */
	SEC_DERIVED_LIST = 0x0210,
	SEC_JOIN_SOURCE_GENS = 0x0211,
	SEC_COMPACT_SOURCE_GENS = 0x0212,
	SEC_GRANULE_SOURCE_GENS = 0x0213,
	SEC_COMPACT_LINEAGE = 0x0214,
	SEC_PREAGG_CD_STAMPS = 0x0215,

	SEC_LEAF_STATS = 0x0300,
	/* 0x0301, 0x0303 and 0x0304 are retired and never written */
	SEC_SCHEMA_DEFAULTS = 0x0305,	/* sift_table: the fast defaults and the dropped attributes the part was written under (col/f2/defaults.h); optional */

	SEC_SCOPE_HDR = 0x0401,
	SEC_SCOPE_DICT = 0x0402,
	SEC_SCOPE_L0_SLICE = 0x0403,
	SEC_SCOPE_L1 = 0x0404,
	SEC_SCOPE_TOPK = 0x0405,
	SEC_SCOPE_MONTHMAP = 0x0406,
	SEC_SCOPE_L2 = 0x0407,
	SEC_SCOPE_KEYDIR = 0x0408,
	SEC_SCOPE_ENT_ROUTE = 0x0409,	/* entity to primary parent routing */
	SEC_SCOPE_MAP_MEAS = 0x040A,
	SEC_SCOPE_MEMBER_KEYS = 0x040B,
	SEC_SCOPE_ROOT = 0x0413,
	SEC_SCOPE_CHUNK = 0x0414,
	SEC_SCOPE_COW_DIR = 0x0415,
	SEC_SCOPE_COW_CHUNK = 0x0416,
	SEC_SCOPE_COW_EM = 0x0417,
	SEC_SCOPE_COW_MM = 0x0418,
	SEC_SCOPE_LINEAGE = 0x0419,
	SEC_SCOPE_PART_OWNER = 0x041A,
	SEC_SCOPE_PART_CONTRIB = 0x041B
} SiftSectionTag;

#endif
