#ifndef SIFT_AGG_REFUSE_INT_H
#define SIFT_AGG_REFUSE_INT_H

#include "postgres.h"
#include "access/tupdesc.h"
#include "nodes/plannodes.h"
#include "utils/memutils.h"
#include "utils/tuplestore.h"

#include "agg/refuse.h"

/* PostgreSQL's fuzz factor of path costs (STD_FUZZ_FACTOR, optimizer/util/pathnode.c): add_path takes paths this close as costing the same */
#define PG_COST_FUZZ	1.01

extern bool sift_refuse_notice;
extern bool sift_refuse_count;

#endif
