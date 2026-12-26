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

#endif							/* SIFT_AGG_HYBRID_SEL_H */
