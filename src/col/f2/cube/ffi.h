#ifndef SIFT_COL_F2_CUBE_FFI_H
#define SIFT_COL_F2_CUBE_FFI_H

#include "core/host.h"
#include "core/store/meas_mask.h"

/* A granule (global index) where rows of a member changed */
typedef struct SiftScopeRowHit
{
	int64		member;
	uint32		granule;
} SiftScopeRowHit;

/* By member, then granule */
typedef struct SiftScopeRowHits
{
	SiftScopeRowHit *v;
	uint32		n;
	uint32		cap;
} SiftScopeRowHits;

#define SIFT_SCOPE_MAP_KEY_BYTES	64

typedef struct SiftScopeMapMeasure
{
	uint16		slot;
	uint16		val_leaf;
	uint16		key_leaf;
	char		key[SIFT_SCOPE_MAP_KEY_BYTES];
	uint8		has_bins;
	uint8		complete;		/* 1: all keys of val_leaf fit <= SIFT_SCOPE_MEAS_CAP and had zero exceptions/JNULL */
	double		bin_cut[2];
} SiftScopeMapMeasure;

typedef struct SiftScopeMapMeasures
{
	uint16		n;
	uint16		built_n;		/* the entries when the nodes were built: later ones were added to a complete leaf, and older nodes have no slot for them */
	SiftScopeMapMeasure entry[SIFT_SCOPE_MEAS_CAP];
	double		slot_cut[SIFT_SCOPE_MEAS_CAP][2];	/* read: the cuts of the measure of each slot that has bins, the bin_cut of a shape read from the object */
} SiftScopeMapMeasures;

typedef struct SiftScopeBaseBins
{
	SiftMeasMask bin_meas;
	double		bin_cut[SIFT_SCOPE_MEAS_CAP][2];
} SiftScopeBaseBins;

struct SiftScopeSection;
struct SiftScopeMeta;
struct SiftScopeCubeAcc;

extern void sift_scope_map_meas_write(StringInfo out, const SiftScopeMapMeasures *maps);
extern bool sift_scope_map_meas_read(SiftScopeMapMeasures *maps, const struct SiftScopeSection *sec);
extern void sift_scope_base_bins_write(StringInfo out, const SiftScopeBaseBins *bins);
extern bool sift_scope_base_bins_read(SiftScopeBaseBins *bins, SiftScopeMapMeasures *maps, const struct SiftScopeSection *sec);
extern void sift_scope_meta_fit(const struct SiftScopeMeta *m, struct SiftScopeCubeAcc *a);

#define SIFT_SCOPE_LIST_MAX			4
#define SIFT_SCOPE_LIST_ENUM_MAX	12
#define SIFT_SCOPE_LIST_VAL_BYTES	64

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

extern void sift_scope_list_meas_write(StringInfo out, const SiftScopeListMeasures *lists);
extern bool sift_scope_list_meas_read(struct SiftScopeMeta *meta, const struct SiftScopeSection *sec);

#endif	/* SIFT_COL_F2_CUBE_FFI_H */
