#ifndef SIFT_FOLD_STORE_H
#define SIFT_FOLD_STORE_H

#include "core/bounds.h"
#include "host_pg/ffi_pg.h"

#define SIFT_FOLD_PAGE_ITEMS 255

typedef struct Placed
{
	uint64		tid;
	uint64		part_gen;
	uint32		granule_id;
	uint16		row;
} Placed;

typedef struct Placement
{
	Placed	   *v;
	int			n;
} Placement;

extern void *sift_rs_fold_store_new(void);
extern void sift_rs_fold_store_free(void *ptr);
extern void sift_rs_fold_store_visits(const void *ptr, uint64 *searches, uint64 *splits);
extern SiftStatus sift_rs_fold_store_want_add(void *ptr, uint64 tid, bool *added_out, SiftErrBuf *err);
extern SiftStatus sift_rs_fold_store_lookup(void *ptr, uint64 tid, uint64 *pg_out, uint32 *g_out, uint16 *r_out, bool *found_out, SiftErrBuf *err);
extern SiftStatus sift_rs_fold_store_leaf_keys(void *ptr, uint32 leaf_id, uint64 *want_out, int cap, int *n_out, uint32 *next_out, SiftErrBuf *err);
extern SiftStatus sift_rs_fold_store_leaf_apply(void *ptr, uint32 leaf_id, const Placed *placed, int nplaced, bool *twice_out, SiftErrBuf *err);

static inline void *
fold_store_new(void)
{
	sift_phase_visit(sift_resource_id(table_delta_maintenance, fold_store_new_visits, count));
	return sift_rs_fold_store_new();
}

static inline void
fold_lower(uint64 n)
{
	while (n-- > 0)
		sift_phase_visit(sift_resource_id(table_delta_maintenance, fold_lower_visits, count));
}

static inline void
fold_split(uint64 n)
{
	while (n-- > 0)
		sift_phase_visit(sift_resource_id(table_delta_maintenance, fold_split_visits, count));
}

static inline void
fold_store_free(void *s)
{
	uint64		searches,
				splits;

	sift_rs_fold_store_visits(s, &searches, &splits);
	fold_lower(searches);
	fold_split(splits);
	sift_phase_visit(sift_resource_id(table_delta_maintenance, fold_store_free_visits, count));
	sift_rs_fold_store_free(s);
}

extern void sift_col_delta_fold_apply_group(SiftRowBuf *rb, const SiftColDeltaPatch *p);
extern bool sift_col_delta_fold_place_hashed(Relation rel, const SiftPartDesc *d, const SiftPart *part, const SiftGranuleDesc *dir, const uint64 *want, int nwant, Placement *pl);

#endif
