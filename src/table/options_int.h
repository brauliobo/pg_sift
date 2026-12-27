#ifndef SIFT_TABLE_OPTIONS_INT_H
#define SIFT_TABLE_OPTIONS_INT_H

#include "access/genam.h"

typedef void (*SiftTblOptionVisit)(const char *name, const char *value, void *arg);

extern void sift_tbl_read_rows(Oid relid, bool missing_index_ok, SiftTblOptionVisit visit, void *arg);

#endif
