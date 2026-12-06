/*
 * col/f2/aux_budget.h - what a part may spend on the sections it carries for the reader's benefit alone: the marks of its key (SEC_KEY_MARKS), the statistics of its columns
 * (SEC_COL_STATS), the skip index (SEC_SKIP_INDEX) and the sketches of quantiles (SEC_KLL). Their sum is at most a hundredth of the bytes of the part's data, and a part that would fit a slot
 * of a packed page (SIFT_PACKED_SLOT_MAX_BYTES) with none of them gets none, so that they never keep it from one. Sections are served in the order of what each saves a query: the zones are
 * never in question (they are not here), then the marks, the statistics, the skip index and the sketches. No setting: the numbers are the part's own.
 * Portable.
 */
#ifndef SIFT_F2_AUX_BUDGET_H
#define SIFT_F2_AUX_BUDGET_H

#include "core/host.h"

#define SIFT_AUX_CAP_PERMILLE		10		/* of the data of the part, all four sections together */
#define SIFT_AUX_COMP_CAP_PERMILLE	15		/* ... and of the data that compresses (what is not a uuid or a raw blob) */
#define SIFT_AUX_STATS_PERMYRIAD	15		/* of the data of the part, what the statistics may take */
#define SIFT_AUX_SKIP_COMP_PERMILLE	5		/* of the data that compresses, what the skip index may take */
#define SIFT_AUX_STATS_MIN_ROWS		4096
#define SIFT_AUX_SKIP_MIN_ROWS		16384
#define SIFT_AUX_KLL_MIN_ROWS		32768
#define SIFT_AUX_KLL_FULL_ROWS		131072
#define SIFT_AUX_KLL_SMALL_K		100
#define SIFT_AUX_BLOOM_MIN_NDV		65		/* fewer distinct values are exact in the dictionary, the zones or a set */
#define SIFT_AUX_TRIGRAM_MIN_AVG	12
#define SIFT_AUX_EXPLICIT_SKIP_CAP	(UINT64_C(64) << 20)	/* safety cap for user-declared skip_index, exempt from auto 0.5-1% cap */
#define SIFT_AUX_SKIP_AGG_CAP		(UINT64_C(64) << 20)	/* aggregate ceiling on total skip_index section/build footprint */

static inline void
sift_aux_skip_caps(uint64 budget, uint64 off_max, uint64 *auto_cap, uint64 *exp_cap)
{
	uint64		agg_cap = Min(off_max, SIFT_AUX_SKIP_AGG_CAP);

	*auto_cap = Min(budget, agg_cap);
	*exp_cap = Max(Min(Max(budget, SIFT_AUX_EXPLICIT_SKIP_CAP), agg_cap), *auto_cap);
}

typedef struct SiftAuxBudget
{
	uint64		cap;			/* bytes all the sections may take together */
	uint64		rem;			/* what is left after those charged */
	uint64		d_total;
	uint64		d_comp;
	uint32		nrows;
	uint32		ng;
	uint32		level;
} SiftAuxBudget;

/*
 * d_total: bytes of the granules and the dictionaries of the part; d_comp: of those, the ones that compress (not the uuids, the raw blobs and the chunks stored as they were); fixed_inline: bytes
 * the part takes in its header page without any of the four sections. A part whose header page and data fit SIFT_PACKED_SLOT_MAX_BYTES with them gets a cap of 0.
 */
extern void sift_aux_begin(SiftAuxBudget *b, uint64 d_total, uint64 d_comp, uint64 fixed_inline, uint32 nrows, uint32 ng, uint32 level);

/* Whether the part gets the marks of its key (nbytes, charged without a cap when it does): the ordered scan seeks by them, so any part of more than one granule keeps them */
extern bool sift_aux_marks(SiftAuxBudget *b, uint64 nbytes);
/* Whether the part gets statistics of its columns (nbytes, charged when it does) */
extern bool sift_aux_col_stats(SiftAuxBudget *b, uint64 nbytes);
/* The bytes the skip index of the part may take: 0 for no skip index; the caller charges what it wrote with sift_aux_charge */
extern uint64 sift_aux_skip_budget(const SiftAuxBudget *b);
/* The k of the sketches of the part: 0 none, the smaller of spec_k and SIFT_AUX_KLL_SMALL_K below SIFT_AUX_KLL_FULL_ROWS, else spec_k */
extern uint32 sift_aux_kll_k(const SiftAuxBudget *b, uint32 spec_k);
/* User-declared sketches = 'kll(...)' are exempt from the auto row/size cap (L0 micro-parts still skip sketches). */
static inline uint32
sift_aux_kll_explicit_k(const SiftAuxBudget *b, uint32 spec_k)
{
	return b->level == 0 ? 0 : spec_k;
}
/* Charges bytes that a section took; false when they were more than what was left (rem is then 0) */
extern bool sift_aux_charge(SiftAuxBudget *b, uint64 bytes);

/* A column's bloom filter is of use when its values are not few and the part has granules to rule out */
extern bool sift_aux_bloom_ok(const SiftAuxBudget *b, uint64 ndv);
/* ... and its trigrams when it is text of some length that no dictionary or promotion holds */
extern bool sift_aux_trigram_ok(const SiftAuxBudget *b, bool is_text, uint64 avg_len, bool promoted_or_dict);

#endif
