/*
 * agg/star/row.h - row and shape extraction helpers for agg/star/run.c.
 */
#ifndef SIFT_AGG_STAR_ROW_H
#define SIFT_AGG_STAR_ROW_H

#include "postgres.h"

#include "executor/tuptable.h"
#include "utils/typcache.h"

#include "agg/ext.h"
#include "agg/star/star.h"

typedef struct StarCell
{
	SiftStarCls cls;
	Oid			typid;
	bool		native;
	int16		typlen;
} StarCell;

typedef struct StarRead
{
	SiftStarShape shape;
	StarCell	key[SIFT_STAR_MAX_KEYS];
	StarCell	pay[SIFT_STAR_MAX_PAY];
	TypeCacheEntry *range_tc;
} StarRead;

extern SiftStarCls sift_star_cls_of_type(Oid typid);
extern uint8 sift_star_int_width(Oid typid);
extern void sift_star_shape_of(const SiftAggExt *x, int d, uint64 budget, SiftStarShape *sh);
extern void sift_star_read_of(const SiftAggExt *x, int d, uint64 budget, StarRead *rd);
extern bool sift_star_take_row(const SiftAggExt *x, int d, const StarRead *rd, TupleTableSlot *slot, bool preserve_nulls, SiftStarRow *row);
extern void sift_star_put_cell(const StarCell *c, Datum v, bool isnull, bool is_key, bool date_to_ts, int64 *i, const char **p, uint32 *len, bool *null);
extern bool sift_star_dim_has_row_ref(const SiftAggXDim *xd);

#endif							/* SIFT_AGG_STAR_ROW_H */
