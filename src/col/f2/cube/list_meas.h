#ifndef SIFT_SCOPE_CUBE_LIST_MEAS_H
#define SIFT_SCOPE_CUBE_LIST_MEAS_H

#include "core/host.h"

#include "col/f2/cube/map_meas.h"

#define SIFT_SCOPE_LIST_MAX			4
#define SIFT_SCOPE_LIST_ENUM_MAX	12
#define SIFT_SCOPE_LIST_VAL_BYTES	64
#define SIFT_LIST_MEAS_BINS			1U

typedef struct SiftScopeListEnum
{
	uint16		leaf;
	uint16		slot;
	char		val[SIFT_SCOPE_LIST_VAL_BYTES];
} SiftScopeListEnum;

typedef struct SiftScopeListMeasure
{
	uint16		parent_leaf;
	uint16		val_leaf;
	uint16		avg_slot;
	uint16		cnt_slot;
	uint8		has_bins;
	uint8		nenums;
	uint8		pad[2];
	uint32		enum_complete_mask;	/* bit e: enums[e].leaf is completely covered across parts */
	double		bin_cut[2];
	SiftScopeListEnum enums[SIFT_SCOPE_LIST_ENUM_MAX];
} SiftScopeListMeasure;

typedef struct SiftScopeListMeasures
{
	uint16		n;
	SiftScopeListMeasure entry[SIFT_SCOPE_LIST_MAX];
} SiftScopeListMeasures;

struct SiftScopeMeta;
struct SiftScopeSection;

static inline uint16
sift_scope_list_meas_slots(const SiftScopeListMeasures *lists)
{
	uint16		total = 0;

	if (lists == NULL)
		return 0;
	for (int i = 0; i < lists->n; i++)
		total += (uint16) (2 + lists->entry[i].nenums);
	return total;
}

static inline uint16
sift_scope_list_meas_end(const SiftScopeListMeasures *lists)
{
	const SiftScopeListMeasure *last;

	if (lists == NULL || lists->n == 0)
		return 0;
	last = &lists->entry[lists->n - 1];
	return (uint16) (last->cnt_slot + 1 + last->nenums);
}

extern void sift_scope_list_meas_write(StringInfo out, const SiftScopeListMeasures *lists);
extern bool sift_scope_list_meas_read(struct SiftScopeMeta *meta, const struct SiftScopeSection *sec);

#endif
