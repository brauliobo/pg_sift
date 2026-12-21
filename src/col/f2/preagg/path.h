#ifndef SIFT_PREAGG_PATH_H
#define SIFT_PREAGG_PATH_H

#include "col/f2/lookup/decl.h"
#include "col/f2/preagg/measure.h"

typedef struct SiftPreaggPathMeasure
{
	const char *name;
	SiftPreaggMeasureFn fn;
	bool		fact;
} SiftPreaggPathMeasure;

typedef struct SiftPreaggPathSpec
{
	const char *unnest;
	const char *const *dims;
	int			ndims;
	const SiftPreaggPathMeasure *measures;
	int			nmeasures;
	const char *bucket;
	const char *element_enum;
	double		cuts[2];
	bool		per_fact;
	const SiftListLookupDecl *list_lookup;
} SiftPreaggPathSpec;

typedef struct SiftPreaggPaths
{
	int			group;
	int			dim[SIFT_PREAGG_MAX_DIMS];
	int		   *measure;
	int			bucket;
	int			enum_leaf;
	int			fk, raw[2], bypass;
} SiftPreaggPaths;

/* Indexed names and canonical paths come from the base relation's schema. */
extern int	sift_preagg_find_group(const SiftColSchema *base, const char *name);
extern const char *sift_preagg_paths_validate(const SiftColSchema *base, const SiftPreaggPathSpec *spec, SiftPreaggPaths *out);
extern const char *sift_preagg_sketch_path(const SiftColSchema *base, int group, const char *name, bool kll, uint16 k,
										  SiftPreaggSketchSpec *out);

extern SiftPreaggDimKind sift_preagg_dimension_kind(const SiftColDef *column);
extern SiftPreaggDimKind sift_preagg_filter_kind(const SiftColDef *column);

#endif
