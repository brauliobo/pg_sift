/*
 * table/f1/vacuum/int.h - PG headers and constants shared by F1 VACUUM/maint.
 */
#ifndef SIFT_TABLE_VACUUM_INT_H
#define SIFT_TABLE_VACUUM_INT_H

#include "postgres.h"

#include "access/genam.h"
#include "access/htup_details.h"
#include "access/reloptions.h"
#include "access/multixact.h"
#include "access/table.h"
#include "access/tableam.h"
#include "access/transam.h"
#include "access/xact.h"
#include "access/xlog.h"
#include "catalog/index.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_class.h"
#include "commands/defrem.h"
#include "commands/vacuum.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "pgstat.h"
#include "postmaster/bgworker.h"
#include "storage/bufmgr.h"
#include "storage/lmgr.h"
#include "storage/procarray.h"
#include "utils/guc.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"
#include "utils/timestamp.h"
#include "utils/tuplesort.h"

#include "col/f1/seg/seg.h"
#include "core/f1/lane.h"
#include "core/ops.h"
#include "core/maint/maint.h"
#include "table/f1/table.h"
#include "table/f1/seg_int.h"
#include "core/cmp.h"

#define COST_DELAY() sift_vacuum_delay_point()
#define VACUUM_CLOSE_PAGES 8
#define DEFRAG_RELOCATE_BYTES ((uint64) 32 << 20)

#endif
