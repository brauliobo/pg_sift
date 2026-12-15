/*
 * agg/hybrid/sel.h - common per-granule snapshot-qualified selection across scope, predicates, text postings, and derived pre-aggregation coverage.
 */
#ifndef SIFT_AGG_HYBRID_SEL_H
#define SIFT_AGG_HYBRID_SEL_H

#include "core/compat.h"
#include "core/host.h"

#define SIFT_GSEL_SPARSE_MAX	64

typedef enum SiftGranuleSelKind
{
	SIFT_GSEL_EMPTY = 0,		/* 0 snapshot-qualified rows: skip granule */
	SIFT_GSEL_ALL,				/* all live rows in granule match and are snapshot-qualified */
	SIFT_GSEL_SPARSE_SELECTED,	/* small subset selected: iterate offsets[0..nselected-1] */
	SIFT_GSEL_SPARSE_EXCLUDED,	/* almost all selected: offsets[0..nexcluded-1] are excluded */
	SIFT_GSEL_DENSE_MIXED		/* mixed bitmap: vectorized granule scan */
} SiftGranuleSelKind;

typedef struct SiftGranuleSel
{
	SiftGranuleSelKind kind;
	uint32		nrows;			/* total rows in granule */
	uint32		nselected;		/* snapshot-qualified selected rows */
	uint32		nexcluded;		/* nrows - nselected */
	bool		snapshot_exact;	/* visibility decided without per-row heap checks */
	bool		scope_covered;	/* scope membership covers all selected rows */
	bool		pred_covered;	/* structured predicates decided without maybe bits */
	bool		text_covered;	/* text postings cover all rows (or no text filter) */
	bool		derived_covered;/* derived preagg/cube can answer this granule directly */
	uint16		offsets[SIFT_GSEL_SPARSE_MAX];
} SiftGranuleSel;

/*
 * Compose a granule's live bitmap with optional scope and text bitmaps and undecided (maybe) bits.
 * NULL live/scope/text bitmaps mean "all rows in [0, nrows)".
 * When out_live != NULL, writes the composed selection bitmap (at least (nrows + 63) / 64 words).
 */
extern void sift_granule_sel_compose(SiftGranuleSel *out, uint32 nrows,
									 const uint64 *live, const uint64 *maybe,
									 const uint64 *scope_mask, const uint64 *text_mask,
									 bool snapshot_exact, bool derived_ok,
									 uint64 *out_live);

extern const char *sift_granule_sel_kind_name(SiftGranuleSelKind kind);

#endif							/* SIFT_AGG_HYBRID_SEL_H */
