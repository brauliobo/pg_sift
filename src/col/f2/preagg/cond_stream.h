/*
 * col/f2/preagg/cond_stream.h - Format 2.4 sparse conditional state streams
 * (SEC_PREAGG_COND_STREAMS) keyed by canonical predicate so FILTER (WHERE ...)
 * measures do not promote filter columns into Cartesian cube dimensions.
 */
#ifndef SIFT_PREAGG_COND_STREAM_H
#define SIFT_PREAGG_COND_STREAM_H

#include "col/f2/part/format.h"
#include "col/f2/preagg/v2.h"

struct SiftColSchema;

#define SIFT_PAG_COND_MAGIC				UINT32_C(0x53434150)	/* "PACS" */
#define SIFT_PAG_COND_VERSION			1
#define SIFT_PREAGG_COND_MAX_TERMS		4
#define SIFT_PREAGG_COND_MAX_STREAMS	16
#define SIFT_PREAGG_COND_STR_MAX		64
#define SIFT_PREAGG_COND_COUNT_STAR		UINT16_C(0xFFFF)

typedef enum SiftPreaggCondOp
{
	SIFT_PCOND_EQ = 1,
	SIFT_PCOND_NE = 2,
	SIFT_PCOND_LT = 3,
	SIFT_PCOND_LE = 4,
	SIFT_PCOND_GT = 5,
	SIFT_PCOND_GE = 6,
	SIFT_PCOND_ISNULL = 7,
	SIFT_PCOND_NOTNULL = 8
} SiftPreaggCondOp;

typedef enum SiftPreaggCondValKind
{
	SIFT_PCOND_VAL_NONE = 0,
	SIFT_PCOND_VAL_I64 = 1,
	SIFT_PCOND_VAL_F64 = 2,
	SIFT_PCOND_VAL_STR = 3
} SiftPreaggCondValKind;

typedef struct SiftPreaggCondTerm
{
	uint16		leaf;
	uint8		op;					/* SiftPreaggCondOp */
	uint8		val_kind;			/* SiftPreaggCondValKind */
	uint32		str_len;
	int64		val_i64;			/* int64 value or bitcast float8 */
	char		str_val[SIFT_PREAGG_COND_STR_MAX];
} SiftPreaggCondTerm;

StaticAssertDecl(sizeof(SiftPreaggCondTerm) == 80, "SiftPreaggCondTerm must be 80 bytes");

typedef struct SiftPreaggCondPred
{
	uint64		pred_hash;
	uint8		nterms;
	uint8		pad[7];
	SiftPreaggCondTerm terms[SIFT_PREAGG_COND_MAX_TERMS];
} SiftPreaggCondPred;

StaticAssertDecl(sizeof(SiftPreaggCondPred) == 336, "SiftPreaggCondPred must be 336 bytes");

typedef struct SiftPreaggCondStreamDesc
{
	SiftPreaggCondPred pred;
	uint16		meas_leaf;			/* SIFT_PREAGG_COND_COUNT_STAR for count(*) */
	uint8		meas_kind;			/* 0 for count(*), else SiftPreaggMeasKind */
	uint8		pad[5];
} SiftPreaggCondStreamDesc;

StaticAssertDecl(sizeof(SiftPreaggCondStreamDesc) == 344, "SiftPreaggCondStreamDesc must be 344 bytes");

typedef struct SiftPreaggCondSecHdr
{
	uint32		magic;
	uint16		version;
	uint16		ncubes;
	uint16		nstreams;
	uint16		pad0;
	uint32		ngranules;
	uint32		nentries;
	uint32		flags;
} SiftPreaggCondSecHdr;

StaticAssertDecl(sizeof(SiftPreaggCondSecHdr) == 24, "SiftPreaggCondSecHdr must be 24 bytes");

typedef struct SiftPreaggCondEntry
{
	uint16		cube_idx;
	uint16		stream_idx;
	uint32		granule;
	uint32		cell_idx;
	uint32		pad0;
	uint64		row_count;
	SiftPreaggMeasure meas;
} SiftPreaggCondEntry;

StaticAssertDecl(sizeof(SiftPreaggCondEntry) == 72, "SiftPreaggCondEntry must be 72 bytes");

typedef struct SiftPreaggCondPart
{
	SiftPreaggCondSecHdr hdr;
	SiftPreaggCondStreamDesc *streams;
	SiftPreaggCondEntry *entries;
} SiftPreaggCondPart;

typedef struct SiftPreaggCondBuild SiftPreaggCondBuild;

extern void sift_preagg_cond_canonicalize(SiftPreaggCondPred *pred);
extern bool sift_preagg_cond_pred_equal(const SiftPreaggCondPred *a, const SiftPreaggCondPred *b);

extern bool sift_preagg_cond_parse_raw(const Node *raw_expr, Relation heap,
									   const int16 *att_leaf, const struct SiftColSchema *schema,
									   SiftPreaggCondPred *out);
extern bool sift_preagg_cond_parse_expr(const List *quals, const struct SiftColSchema *schema,
										const int *first, const int16 *phys_map,
										SiftPreaggCondPred *out);
extern void sift_preagg_cond_eval_batch(const SiftPreaggCondPred *pred,
										const SiftColIn *cols, const SiftDictEnc *const *dicts,
										int nrows, const bool *selected, uint64 *bits);

extern SiftPreaggCondBuild *sift_preagg_cond_build_begin(const SiftPreaggPlan *plan,
														 const SiftPreaggCondStreamDesc *streams,
														 int nstreams, uint32 ngranules);
extern void sift_preagg_cond_build_add_granule(SiftPreaggCondBuild *cb, uint32 g,
											   const SiftPreaggCubeDesc *cubes, int ncubes,
											   const SiftColIn *cols, int nrows,
											   const SiftDictEnc *const *dicts,
											   const bool *selected,
											   const void *const *gran_cells,
											   const uint32 *gran_ncells);
extern void *sift_preagg_cond_build_finish(SiftPreaggCondBuild *cb, uint64 *len_out);

struct SiftPreaggIndexSpec;
struct SiftPreaggPartInput;
extern void *sift_preagg_cond_build_from_sec(const struct SiftPreaggIndexSpec *spec,
											 const struct SiftPreaggPartInput *input,
											 const SiftDictEnc *const *dicts,
											 const SiftGranuleDesc *dir,
											 const void *pag_sec, uint64 pag_len,
											 uint32 first_gran, uint32 ng, bool by_granule,
											 uint64 *len_out);

extern SiftPreaggCondPart *sift_preagg_cond_open(Relation rel, const SiftPart *part);
extern int sift_preagg_cond_find_stream(const SiftPreaggCondStreamDesc *streams, int nstreams,
										const SiftPreaggCondPred *pred, int meas_leaf,
										bool is_count_star);
extern const SiftPreaggCondEntry *sift_preagg_cond_lookup(const SiftPreaggCondPart *cp,
														  uint16 cube_idx, uint32 granule,
														  uint32 cell_idx, uint16 stream_idx);

#endif							/* SIFT_PREAGG_COND_STREAM_H */
