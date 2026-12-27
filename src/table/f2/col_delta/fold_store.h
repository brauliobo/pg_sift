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

extern void *sift_rs_fold_store_new(void);
extern void sift_rs_fold_store_free(void *ptr);
extern void sift_rs_fold_store_visits(const void *ptr, uint64 *searches, uint64 *splits);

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

#endif
