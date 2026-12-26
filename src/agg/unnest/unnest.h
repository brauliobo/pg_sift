/*
 * agg/unnest/unnest.h - LATERAL jsonb_array_elements, jsonb_to_recordset, jsonb_each and unnest over the arrays an index of format major 2 keeps as columns: the rows of a batch (the parents) own
 * the elements their array layout gives (agg/vec.h SiftArrayLayout: the length of each parent and the offset of its first element in the columns of the elements), and the pairs of (parent, element)
 * are made without a document being read or an array being built. A parent without an element that passes the quals of the element is kept as one pair with no element when the join is a left
 * one; the parents the columns cannot hold (the document was not an array, or had more elements than the index keeps: poison) are told to the caller, which reads their rows from the heap.
 *
 * The same layout answers the questions that are one answer a parent: its length (jsonb_array_length, cardinality), whether one of its elements satisfies a test (jsonb_path_exists, && with an
 * array, any(...)), and the value of the key of a map (the elements of a jsonb object whose keys are the strings of one column and whose values are those of another).
 *
 * Three questions need no pair at all, and the consumer asks them instead of expanding when the query allows (each reads the layout and, for the last two, a bitmap of the elements):
 *   - the weight of a parent, the number of pairs it gives (sift_unnest_weights): COUNT(*) and the aggregates of parent columns fold each parent once, times its weight, and no element column is read;
 *   - the elements that count (sift_unnest_elem_mask): when no parent column is read, the pairs are the elements of the live parents that pass the test of the element, counted or grouped by their
 *     dictionary codes (sift_unnest_count_codes) with nothing gathered;
 *   - whether a parent has an element that passes (sift_unnest_semi): EXISTS over the unnest, and COUNT(DISTINCT parent key) when the key of the parent is one a row.
 *
 * Portable: only core/host.h, core/popcount.h and agg/vec.h.
 */
#ifndef SIFT_AGG_UNNEST_UNNEST_H
#define SIFT_AGG_UNNEST_UNNEST_H

#include "core/host.h"
#include "core/popcount.h"

#include "agg/vec.h"

#define SIFT_UNNEST_NONE	UINT32_MAX

typedef struct SiftUnnestIn
{
	const SiftArrayLayout *lay;
	const uint64 *parent_mask;	/* the parents that take part (n_parents bits) */
	const uint64 *elem_mask;	/* the elements that pass the quals of the element (n_elems bits); NULL: all of them */
	const uint64 *poison;		/* the parents whose column cannot hold their array (n_parents bits); NULL: none */
	const uint64 *doc_valid;	/* the parents whose document is not NULL; NULL: all. A NULL document has no elements */
	bool		left;			/* LEFT JOIN LATERAL ... ON true: a parent with no element is one pair with SIFT_UNNEST_NONE */
} SiftUnnestIn;

typedef struct SiftUnnestCursor
{
	uint32		parent;
	uint32		elem;			/* the next element to look at of the parent, once in_parent */
	bool		in_parent;
	bool		emitted;		/* the parent has given a pair already */
} SiftUnnestCursor;

/*
 * The pairs, at most cap of them, resumed from the cursor: parent_idx[k] and elem_idx[k] (an index of the columns of the elements, SIFT_UNNEST_NONE for the NULL of a left join). The parents of poison
 * are not given: their bits are set in fallback (n_parents bits, the caller clears them). Returns how many pairs.
 */
extern uint32 sift_unnest_expand(const SiftUnnestIn *in, SiftUnnestCursor *cur, uint32 *parent_idx, uint32 *elem_idx, uint32 cap, uint64 *fallback);
extern bool sift_unnest_done(const SiftUnnestIn *in, const SiftUnnestCursor *cur);

/* The bits of bits set in [lo, hi); NULL: all of them */
extern uint32 sift_unnest_count_bits(const uint64 *bits, uint32 lo, uint32 hi);

#endif							/* SIFT_AGG_UNNEST_UNNEST_H */
