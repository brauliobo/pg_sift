#ifndef SIFT_F2_PROJ_H
#define SIFT_F2_PROJ_H

#include "core/host.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "core/f2/manifest/manifest.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/part/ffi.h"
#include "col/f2/del/pend.h"
#include "col/f2/vacuum/ffi.h"

#define SIFT_PROJ_MAX_COLS		32
#define SIFT_PROJ_NAME_LEN		NAMEDATALEN
#define SIFT_PROJ_PART_ID		1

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

typedef struct SiftProjColumn
{
	const char *name;
	SiftCellKind kind;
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

typedef struct SiftProjKey
{
	int16		leaf;
	bool		desc;
	bool		nulls_first;
	bool		notnull;
} SiftProjKey;

typedef struct SiftProjSpec
{
	int			nkeys;
	SiftProjKey key[SIFT_PROJ_MAX_COLS];
	bool		all_columns;
	int			ninclude;
	int16		include[SIFT_PROJ_MAX_COLS];
} SiftProjSpec;

typedef struct SiftProjLayoutCol
{
	uint8		role;
	SiftCellKind kind;
	int16		leaf;
} SiftProjLayoutCol;

#define SIFT_PROJ_LAYOUT_MAX	(4 * SIFT_PROJ_MAX_COLS + 2)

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

typedef struct SiftProjServeIn
{
	const SiftPartDesc *base;
	const SiftProjLink *link;
	SiftProjHostVis vis;
	bool		part_has_pend;
	uint64		col_delta_bloom;
	uint64		proj_att_bloom;
	uint64		proj_key_bloom;	/* sort keys only: a patch of one of them sends the part to the base */
} SiftProjServeIn;

typedef struct SiftProjPartServe
{
	uint8		serve;
	uint8		why;
	uint64		proj_gen;
} SiftProjPartServe;

extern SiftProjPartServe sift_proj_serve_part(const SiftProjServeIn *in);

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

typedef struct SiftProjCursor SiftProjCursor;
typedef struct SiftProjRead SiftProjRead;
extern SiftProjRead *sift_proj_read_open(Relation rel, const SiftPartDesc *d, uint32 part_id);
extern SiftProjCursor *sift_proj_cursor_on(SiftProjRead *read, const SiftPartSpec *spec, bool dead_only);
extern bool sift_proj_cursor_next(SiftProjCursor *c, const SiftRowBuf **rows, int *r);
extern void sift_proj_cursor_close(SiftProjCursor *c);

struct SiftKeySpec;
struct SiftKeyPlan;
extern bool sift_proj_cursor_seek(SiftProjCursor *c, const struct SiftKeySpec *ks, const struct SiftKeyPlan *plan);
extern void sift_proj_cursor_progressive(SiftProjCursor *c);

/* What the host knows of a part's visibility before it asks the rules: the inserters, the deletion vector, and for a sift_col the heap blocks of the part that are not all-visible */
typedef struct SiftProjVisIn
{
	bool		inserts_settled;	/* every inserter committed and older than the snapshot (sift_vis_part_inserts_settled) */
	bool		has_dv;
	bool		dv_settled;			/* every deleter of the vector committed and older than the snapshot */
	bool		heap_host;			/* a sift_col: the heap decides the rows the part cannot */
	bool		sort_kind;
	bool		has_envelope;		/* the part has an address range (tid_max != 0) */
	bool		dirty_vm;		/* heap_host and AGG: the address range includes a heap block that is not all-visible */
} SiftProjVisIn;

extern SiftProjHostVis sift_proj_vis_class(const SiftProjVisIn *in);

/* SORT: the address is out of the answer (dead in the vector, or pending), tested on a hash and no page */
static inline bool
sift_proj_sort_row_dead(const SiftPendDelIndex *dv_dead, const SiftPendDelIndex *pend, uint64 tid)
{
	return (dv_dead != NULL && sift_pdel_idx_has(dv_dead, tid)) || (pend != NULL && sift_pdel_idx_has(pend, tid));
}

#endif	/* SIFT_F2_PROJ_H */
