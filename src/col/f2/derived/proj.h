#ifndef SIFT_F2_DERIVED_PROJ_H
#define SIFT_F2_DERIVED_PROJ_H

#include "col/f2/derived/derived.h"
#include "col/f2/proj/proj.h"

extern bool sift_derived_proj_spec(Relation index, const SiftDerivedBase *base, const SiftProjColumns *cols, SiftProjSpec *spec, bool creating);

#endif
