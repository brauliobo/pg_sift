#ifndef SIFT_PREAGG_QUANTILE_H
#define SIFT_PREAGG_QUANTILE_H

#include "col/kll.h"

extern bool sift_preagg_index_kll(Relation heap, Oid indexoid, AttrNumber att, Snapshot snap, SiftKll *sketch);

#endif
