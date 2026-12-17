#ifndef SIFT_TABLE_UTILITY_REBIND_H
#define SIFT_TABLE_UTILITY_REBIND_H

#include "nodes/pg_list.h"

extern List *sift_tbl_rebind_read(bool concurrent);
extern void sift_tbl_rebind_rebuilt(List *named);

#endif
