#ifndef SIFT_AGG_REFUSE_INT_H
#define SIFT_AGG_REFUSE_INT_H

#include "postgres.h"
#include "access/tupdesc.h"
#include "nodes/plannodes.h"
#include "utils/memutils.h"
#include "utils/tuplestore.h"

#include "agg/planning.h"

extern bool sift_refuse_notice;
extern bool sift_refuse_count;

#endif
