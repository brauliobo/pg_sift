#ifndef SIFT_AGG_PLAN_CTE_SCOPE_H
#define SIFT_AGG_PLAN_CTE_SCOPE_H

#include "nodes/parsenodes.h"

#define CTE_MAX_COPIES 32

typedef enum CteDimension
{
	CTE_DIMENSION_NONE,
	CTE_DIMENSION_PLAIN,
	CTE_DIMENSION_UNION
} CteDimension;

#endif
