#ifndef SIFT_TABLE_UTILITY_VALIDATE_H
#define SIFT_TABLE_UTILITY_VALIDATE_H

#include "access/tableam.h"

extern void sift_concurrent_validation_remember(Relation heap, Relation index, TableScanDesc scan);
extern bool sift_concurrent_validation_start(Relation heap, Relation index);
extern void sift_concurrent_validation_arm(Relation heap);

#endif
