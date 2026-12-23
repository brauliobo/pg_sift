#ifndef SIFT_SCOPE_CUBE_MAP_MEAS_H
#define SIFT_SCOPE_CUBE_MAP_MEAS_H

#include "core/host.h"
#include "core/store/meas_mask.h"

#define SIFT_SCOPE_MAP_KEY_BYTES	64
#define SIFT_MAP_MEAS_BINS		1U
#define SIFT_MAP_MEAS_COMPLETE	2U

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
extern void sift_scope_base_bins_of(SiftMeasMask bin_meas, const double (*bin_cut)[2], const SiftScopeMapMeasures *maps, SiftScopeBaseBins *out);
extern void sift_scope_base_bins_write(StringInfo out, const SiftScopeBaseBins *bins);
extern bool sift_scope_base_bins_read(SiftScopeBaseBins *bins, SiftScopeMapMeasures *maps, const struct SiftScopeSection *sec);
extern void sift_scope_meta_fit(const struct SiftScopeMeta *m, struct SiftScopeCubeAcc *a);

static inline bool
sift_scope_meta_fitted(const struct SiftScopeMeta *m, bool ok, struct SiftScopeCubeAcc *out)
{
	if (ok)
		sift_scope_meta_fit(m, out);
	return ok;
}

#endif
