#ifndef SIFT_SCOPE_CUBE_MAP_MEAS_H
#define SIFT_SCOPE_CUBE_MAP_MEAS_H

#include "core/host.h"

#define SIFT_SCOPE_MEAS_CAP		16
#define SIFT_SCOPE_MAP_KEY_BYTES	64

typedef struct SiftScopeMapMeasure
{
	uint16		slot;
	uint16		val_leaf;
	uint16		key_leaf;
	char		key[SIFT_SCOPE_MAP_KEY_BYTES];
	uint8		has_bins;
	double		bin_cut[2];
} SiftScopeMapMeasure;

typedef struct SiftScopeMapMeasures
{
	uint16		n;
	SiftScopeMapMeasure entry[SIFT_SCOPE_MEAS_CAP];
	double		slot_cut[SIFT_SCOPE_MEAS_CAP][2];	/* read: the cuts of the measure of each slot that has bins, the bin_cut of a shape read from the object */
} SiftScopeMapMeasures;

struct SiftScopeSection;

extern void sift_scope_map_meas_write(StringInfo out, const SiftScopeMapMeasures *maps);
extern bool sift_scope_map_meas_read(SiftScopeMapMeasures *maps, const struct SiftScopeSection *sec);

#endif
