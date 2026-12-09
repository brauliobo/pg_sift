/*
 * col/f2/proj/proj.h - ordered projection (sift_proj) spec, layout, link, and cursor types/APIs.
 */
#ifndef SIFT_F2_PROJ_H
#define SIFT_F2_PROJ_H

#include "core/host.h"

#include "col/f2/preagg/measure.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "core/f2/manifest/manifest.h"

#define SIFT_PROJ_MAX_COLS		32
#define SIFT_PROJ_NAME_LEN		NAMEDATALEN
#define SIFT_PROJ_PART_ID		1

#define SIFT_PROJLINK_HAS_WHERE_EXC	(UINT32_C(1) << 1)

typedef struct SiftProjLink
{
	uint64		src_gen;
	uint64		proj_gen;
	uint64		src_dv_gen;
	uint32		src_ndead;
	uint32		flags;
} SiftProjLink;

typedef struct SiftProjParts
{
	SiftPartDesc *parts;
	int			nparts;
	SiftProjLink *links;
	int			nlinks;
} SiftProjParts;

/* ---- the columns of the relation a spec names ---- */

typedef enum SiftProjTime
{
	SPT_NONE = 0,
	SPT_TIMESTAMP,
	SPT_DATE,
	SPT_TIMESTAMPTZ
} SiftProjTime;

typedef struct SiftProjColumn
{
	const char *name;
	SiftCellKind kind;
	uint8		time;
	uint8		scale;
	bool		numeric;
	bool		boolean;
	bool		usable;
} SiftProjColumn;

typedef struct SiftProjColumns
{
	int			n;
	const SiftProjColumn *col;
} SiftProjColumns;

/* ---- the spec ---- */

typedef enum SiftProjFn
{
	SPF_COLUMN = 0,
	SPF_TRUNC
} SiftProjFn;

typedef enum SiftProjUnit
{
	SPU_NONE = 0,
	SPU_MINUTE,
	SPU_HOUR,
	SPU_DAY,
	SPU_WEEK,
	SPU_MONTH,
	SPU_QUARTER,
	SPU_YEAR
} SiftProjUnit;

typedef enum SiftProjOp
{
	SPO_LT = 0,
	SPO_LE,
	SPO_EQ,
	SPO_GE,
	SPO_GT,
	SPO_NE,
	SPO_IN,
	SPO_IS_NULL,
	SPO_IS_NOT_NULL
} SiftProjOp;

typedef struct SiftProjKey
{
	int16		leaf;
	uint8		fn;
	uint8		unit;
	bool		desc;
	bool		nulls_first;
} SiftProjKey;

typedef struct SiftProjSpec
{
	int			nkeys;
	SiftProjKey key[SIFT_PROJ_MAX_COLS];
	bool		all_columns;
	int			ninclude;
	int16		include[SIFT_PROJ_MAX_COLS];
	int16		distinct_leaf;
} SiftProjSpec;

/* ---- the columns of the parts of a projection ---- */

typedef enum SiftProjRole
{
	SPR_KEY = 0,
	SPR_INCLUDE
} SiftProjRole;

typedef struct SiftProjLayoutCol
{
	uint8		role;
	SiftCellKind kind;
	int16		leaf;
} SiftProjLayoutCol;

#define SIFT_PROJ_LAYOUT_MAX	(4 * SIFT_PROJ_MAX_COLS + 2)
extern int	sift_proj_layout_width(const SiftProjSpec *s, const SiftProjColumns *cols);
extern int	sift_proj_layout(const SiftProjSpec *s, const SiftProjColumns *cols, SiftProjLayoutCol *out);

/* ---- which base parts a projection stands for ---- */

typedef enum SiftProjServe
{
	SPS_BASE = 0,
	SPS_EXACT,
	SPS_OVERLAY
} SiftProjServe;

typedef enum SiftProjWhy
{
	SPW_SERVED = 0,
	SPW_NO_LINK,
	SPW_NOT_SETTLED,
	SPW_DV_CHANGED,
	SPW_COL_DELTA,
	SPW_PEND_DEL,
	SPW_WHERE_EXC
} SiftProjWhy;

typedef enum SiftProjHostVis
{
	SPV_UNSETTLED = 0,
	SPV_CLEAN,
	SPV_SETTLED_DV,
	SPV_LIVE_DV,
	SPV_SORT_INS_SETTLED
} SiftProjHostVis;

#define SIFT_PROJ_OVERLAY_DEAD_DENOM	16
#define SIFT_PROJ_SORT_DV_OVERLAY_MAX	4096

typedef struct SiftProjServeIn
{
	const SiftPartDesc *base;
	const SiftProjLink *link;
	SiftProjHostVis vis;
	bool		part_has_pend;
	uint64		col_delta_bloom;
	uint64		proj_att_bloom;
} SiftProjServeIn;

typedef struct SiftProjPartServe
{
	uint8		serve;
	uint8		why;
	uint64		proj_gen;
} SiftProjPartServe;

extern SiftProjPartServe sift_proj_serve_part(const SiftProjServeIn *in);
extern bool sift_proj_dv_unchanged(const SiftPartDesc *base, const SiftProjLink *link);
extern void sift_proj_spec_uses(const SiftProjSpec *s, const SiftProjColumns *cols, bool *used);
extern const SiftProjLink *sift_proj_link_of(const SiftProjParts *p, uint64 src_gen);

struct SiftF2Store;

extern SiftProjColumns sift_proj_columns_of_store(Relation rel, const struct SiftF2Store *store);

typedef struct SiftProjPartSpec
{
	SiftPartSpec spec;
	int			nlay;
	SiftProjLayoutCol lay[SIFT_PROJ_LAYOUT_MAX];
	SiftCellKind kinds[SIFT_PROJ_LAYOUT_MAX];
	uint8		hints[SIFT_PROJ_LAYOUT_MAX];
	uint8		scales[SIFT_PROJ_LAYOUT_MAX];
	uint16		sort[SIFT_KEY_ORDER_MAX];
} SiftProjPartSpec;

extern void sift_proj_part_spec(const struct SiftF2Store *store, const SiftProjSpec *s, const SiftProjColumns *cols, SiftProjPartSpec *out);

typedef void (*SiftProjRowFn) (void *arg, const SiftRowBuf *rows, int r);
struct SiftPart;
extern void sift_proj_scan_granule(Relation rel, const struct SiftPart *part, uint32 g, const SiftPartSpec *spec, const SiftColRemap *remap, const uint64 *mask, SiftProjRowFn fn, void *arg);

typedef struct SiftProjCursor SiftProjCursor;
typedef struct SiftProjRead SiftProjRead;
extern SiftProjRead *sift_proj_read_open(Relation rel, const SiftPartDesc *d, uint32 part_id);
extern SiftProjCursor *sift_proj_cursor_on(SiftProjRead *read, const SiftPartSpec *spec, bool dead_only);
extern SiftProjCursor *sift_proj_cursor_open(Relation rel, const SiftPartDesc *d, uint32 part_id, const SiftPartSpec *spec, bool dead_only);
extern bool sift_proj_cursor_next(SiftProjCursor *c, const SiftRowBuf **rows, int *r);
extern void sift_proj_cursor_close(SiftProjCursor *c);

struct SiftKeySpec;
struct SiftKeyPlan;
extern bool sift_proj_cursor_seek(SiftProjCursor *c, const struct SiftKeySpec *ks, const struct SiftKeyPlan *plan);
extern void sift_proj_cursor_window(SiftProjCursor *c, int64 lo, int64 hi);
extern void sift_proj_cursor_columns(SiftProjCursor *c, const bool *want);
extern void sift_proj_cursor_remap(SiftProjCursor *c, const SiftColRemap *remap);
extern void sift_proj_cursor_progressive(SiftProjCursor *c);
extern void sift_proj_cursor_stats(const SiftProjCursor *c, uint32 *skipped, uint32 *read);

#endif							/* SIFT_F2_PROJ_H */
