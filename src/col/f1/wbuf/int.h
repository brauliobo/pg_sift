/*
 * col/f1/wbuf/int.h - what the files of the write buffer share
 * the types of its pages and rows and the statics one file calls from another
 */
#ifndef SIFT_COL_WBUF_INT_H
#define SIFT_COL_WBUF_INT_H

#include "col/f1/wbuf.h"
#include "core/f1/lane.h"

/*
 * The head of a page of a buffer of format SIFT_COL_FORMAT_WBUFKEY (the entry says): the lane head, then the range of the keys of the rows that start on the page, the values of the leaf
 * the index is cut by. The range is of the rows the page ever held (a row VACUUM flags dead stays in it, so a range is never narrower than what a read needs); a row whose key is NULL is in none
 * (no condition on the key selects it) and a row whose key is an overflow value makes the page unskippable (SIFT_WBUFPAGE_KEYUNK).
 */
typedef struct SiftColPageHead
{
	SiftLanePageHead lane;
	int64		kmin;
	int64		kmax;
} SiftColPageHead;

#define SiftColPageKeys(page)	((SiftColPageHead *) SiftPageGetData(page))

/* The key of a row as its page keeps it: has is false for a NULL key, unknown for an overflow value; none of them for a buffer of a format without ranges (key NULL in wbuf_put_piece) */
typedef struct WbufKey
{
	int			leaf;
	bool		has;
	bool		unknown;
	int64		v;
} WbufKey;

/* Element count of a group leaf's value in a row (absent array: none) */
static inline uint64
elem_count(const SiftColValue *v)
{
	return v->isnull ? 0 : v->v.i;
}

extern void	wbuf_put_piece(Page page, const ItemPointerData *tid, uint16 flags, const char *payload, Size len, const WbufKey *key);

#endif
