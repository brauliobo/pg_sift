/*
 * col/shred/dyn.h - Format 2.1 automatic per-part dynamic JSONB shredding (SIFT_F21_DYN_JSONB).
 *
 * ClickHouse-style per-part dynamic subcolumns supporting 100..10,000+ keys without static
 * DDL `paths`:
 *   - Discovers frequent keys automatically per part and promotes them to typed dynamic
 *     subcolumns with inline Dynamic/Variant type tags (SiftDynTypeTag).
 *   - Residual-only storage: promoted keys are stripped from residual JSONB documents
 *     (zero 2x raw JSONB duplication, lifting the 8,192-elem/granule cliff).
 *   - Per-subcolumn, per-granule zone maps (min/max/nulls/type_mask) and 64-bit bloom skip
 *     filters remain 100% active even when mixed-type values or >4 KB blobs coexist in the
 *     same subcolumn (no SEC_VARIANT_EXC nuclear exclusion).
 *   - Self-contained SEC_DYN_JSONB binary format for Format 2.1 parts & S3 tiering.
 */
#ifndef SIFT_SHRED_DYN_H
#define SIFT_SHRED_DYN_H

#include "core/host.h"
#include "utils/jsonb.h"

#define SIFT_DYN_MAGIC				UINT32_C(0x5346444A)	/* "SFDJ" */
#define SIFT_DYN_VERSION			1
#define SIFT_DYN_SUBCOL_DEFAULT		256
#define SIFT_DYN_DEFAULT_GRAN_ROWS	1024
#define SIFT_DYN_BLOB_THRESHOLD		4096

/* Inline Dynamic/Variant type tags stored per row per dynamic subcolumn */
typedef enum SiftDynTypeTag
{
	SIFT_DYN_ABSENT = 0,
	SIFT_DYN_NULL = 1,
	SIFT_DYN_BOOL = 2,
	SIFT_DYN_INT64 = 3,
	SIFT_DYN_FLOAT64 = 4,
	SIFT_DYN_STRING = 5,
	SIFT_DYN_ARRAY = 6,
	SIFT_DYN_OBJECT = 7,
	SIFT_DYN_BLOB = 8			/* >4 KB string/value stored in direct blob arena */
} SiftDynTypeTag;

#define SIFT_DYN_TAG_BIT(t)			(UINT16_C(1) << (uint32) (t))

#define SIFT_DYN_Z_HAS_INT			(UINT16_C(1) << 0)
#define SIFT_DYN_Z_HAS_FLOAT		(UINT16_C(1) << 1)
#define SIFT_DYN_Z_HAS_STR			(UINT16_C(1) << 2)
#define SIFT_DYN_Z_HAS_BLOB			(UINT16_C(1) << 3)
#define SIFT_DYN_Z_HAS_MIXED		(UINT16_C(1) << 4)

/* Per-granule zone map + 64-bit bloom skip filter for one dynamic subcolumn */
typedef struct SiftDynZone
{
	int64		imin;
	int64		imax;
	double		fmin;
	double		fmax;
	uint64		bloom;			/* 64-bit bloom skip index over typed values in this granule */
	uint32		str_min_len;
	uint32		str_max_len;
	uint32		n_present;
	uint32		n_null;
	uint32		n_int;
	uint32		n_float;
	uint32		n_str;
	uint32		n_blob;
	uint16		type_mask;		/* OR of SIFT_DYN_TAG_BIT(tag) seen in this granule */
	uint16		flags;			/* SIFT_DYN_Z_* */
	uint32		pad;
} SiftDynZone;

StaticAssertDecl(sizeof(SiftDynZone) == 80, "SiftDynZone must be 80 bytes");

/* Runtime value returned by dynamic path lookup */
typedef struct SiftDynValue
{
	SiftDynTypeTag tag;
	bool		b;
	int64		i;
	double		f;
	const char *s;
	uint32		slen;
} SiftDynValue;

/* Configuration for automatic per-part dynamic JSONB shredding */
typedef struct SiftDynConfig
{
	uint32		max_subcols;		/* max promoted dynamic subcolumns per part (default 256) */
	uint32		min_rows_promote;	/* minimum row occurrences for promotion (default 2) */
	uint32		granule_rows;		/* rows per zone/skip granule (default 1024) */
	uint32		blob_threshold;		/* byte threshold for SIFT_DYN_BLOB (default 4096) */
	int16		jsonb_att;			/* source table AttrNumber (0 = unspecified/legacy) */
	const uint32 *granule_ends;		/* optional ascending cumulative row counts per granule */
	uint32		ngranule_ends;		/* length of granule_ends (0 = uniform granule_rows) */
} SiftDynConfig;

typedef struct SiftDynBuilder SiftDynBuilder;
typedef struct SiftDynPart SiftDynPart;

typedef struct SiftDynStats
{
	uint32		nrows;
	uint32		ngranules;
	uint32		n_distinct_keys;
	uint32		n_subcols;
	uint64		raw_input_bytes;
	uint64		subcol_bytes;
	uint64		residual_bytes;
	uint64		blob_bytes;
	uint32		mixed_type_subcols;
	uint32		blob_values;
} SiftDynStats;

/* Builder lifecycle (creates in CurrentMemoryContext) */
extern SiftDynBuilder *sift_dyn_builder_create(const SiftDynConfig *cfg);
extern void sift_dyn_builder_free(SiftDynBuilder *b);

/* Ingest a PostgreSQL Jsonb document as the next row */
extern void sift_dyn_builder_add_jsonb(SiftDynBuilder *b, Jsonb *jb);
extern void sift_dyn_builder_put_jbv(SiftDynBuilder *b, const char *ks, uint32 kl, const JsonbValue *v);

/* Portable row/KV ingestion (also usable in standalone C unit tests) */
extern void sift_dyn_builder_begin_row(SiftDynBuilder *b);
extern void sift_dyn_builder_put_null(SiftDynBuilder *b, const char *key, uint32 klen);
extern void sift_dyn_builder_put_bool(SiftDynBuilder *b, const char *key, uint32 klen, bool v);
extern void sift_dyn_builder_put_i64(SiftDynBuilder *b, const char *key, uint32 klen, int64 v);
extern void sift_dyn_builder_put_f64(SiftDynBuilder *b, const char *key, uint32 klen, double v);
extern void sift_dyn_builder_put_str(SiftDynBuilder *b, const char *key, uint32 klen, const char *s, uint32 slen);
extern void sift_dyn_builder_put_raw_json(SiftDynBuilder *b, const char *key, uint32 klen, SiftDynTypeTag tag, const char *raw, uint32 rlen);
extern void sift_dyn_builder_end_row(SiftDynBuilder *b);

/* Finalize per-part dynamic subcolumns + residual-only storage */
extern SiftDynPart *sift_dyn_builder_finish(SiftDynBuilder *b);
extern void sift_dyn_part_free(SiftDynPart *p);

/* Introspection & stats */
extern SiftDynStats sift_dyn_part_stats(const SiftDynPart *p);
extern int16 sift_dyn_part_attno(const SiftDynPart *p);
extern int	sift_dyn_find_subcol(const SiftDynPart *p, const char *key, uint32 klen);
extern uint16 sift_dyn_subcol_type_mask(const SiftDynPart *p, int subcol);
extern const SiftDynZone *sift_dyn_subcol_zone(const SiftDynPart *p, int subcol, uint32 g);

/* Zone & bloom skip pruning (NEVER disabled by mixed types or >4 KB blobs!) */
extern bool sift_dyn_zone_may_match_i64(const SiftDynZone *z, int64 lo, int64 hi);
extern bool sift_dyn_skip_may_match_i64(const SiftDynZone *z, int64 val);
extern bool sift_dyn_skip_may_match_str(const SiftDynZone *z, const char *s, uint32 slen);

/* Read a single key for a row (checks dynamic subcolumn first, falls back to residual) */
extern bool sift_dyn_get_value(const SiftDynPart *p, uint32 row, const char *key, uint32 klen, SiftDynValue *out);

/* Reconstruct full PostgreSQL Jsonb for row by merging dynamic subcolumns + residual */
extern Jsonb *sift_dyn_reconstruct_jsonb(const SiftDynPart *p, uint32 row);

/* Self-contained SEC_DYN_JSONB binary serialization / deserialization */
extern void *sift_dyn_serialize(const SiftDynPart *p, uint64 *len_out);
extern void *sift_dyn_serialize_zones(const SiftDynPart *p, uint64 *len_out);
extern SiftDynPart *sift_dyn_deserialize(const void *buf, uint64 len);

#endif							/* SIFT_SHRED_DYN_H */
