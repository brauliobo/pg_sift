/*
 * col/am/format_ops.h - the column access method by on-disk format: the callbacks PostgreSQL calls and the transaction hooks, one table per format major.
 * col/am/am.c is the only handler; it resolves the table of a relation once (the format major of its block 0, core/ffi.h, kept in its relcache entry)
 * and of a scan once (its first field), so a callback is one pointer load away from its format. A format's files include no file of another format.
 */
#ifndef SIFT_COL_FORMAT_OPS_H
#define SIFT_COL_FORMAT_OPS_H
#include "access/amapi.h"
#include "fmgr.h"
struct SiftCheck;
struct SiftColDef;
struct SiftColRel;
struct SiftColSchema;
struct SiftColJournalOps;
typedef enum SiftColSqlFn
{
	SIFT_SQL_SPACE,
	SIFT_SQL_EXTENTS,
	SIFT_SQL_SHRINK_HISTORY,
	SIFT_SQL_INDEX_INFO,
	SIFT_SQL_SEGMENTS,
	SIFT_SQL_LEAVES,
	SIFT_SQL_SECTIONS,
	SIFT_SQL_VERIFY,
	SIFT_SQL_MAINTAIN,
	SIFT_SQL_MAINTENANCE_DUE,
	SIFT_SQL_MAINTENANCE_STATUS,
	SIFT_SQL_TRACKING,
	SIFT_SQL_WORKER_STATE,
	SIFT_SQL_WORKER_HISTORY,
	SIFT_SQL_REFRESH,
	SIFT_SQL_CLUSTERING
} SiftColSqlFn;
#define SIFT_SQL_CHOICES ((SiftColSqlFn) (SIFT_SQL_CLUSTERING + 1))
typedef struct SiftColFormatOps
{
	uint16		major;
	const char *name;
	int64		first_build_phase;
	int			(*max_leaves) (void);
	bool		infer_paths;
	int			(*derived_leaves) (Relation index, struct SiftColRel *rel, struct SiftColDef *defs, int n, int max);
	void		(*init_rel) (Relation index, struct SiftColRel *rel, const struct SiftColDef *defs, char **names);
	bool		(*stored_layout) (Relation index, uint32 *hash, uint32 *flags);
	bool		(*rekey_layout) (Relation index, const struct SiftColSchema *schema, uint32 hash, int attno, const char *from, const char *to);
	bool		(*take_leaves) (Relation index);
	void		(*alter_check) (Relation index, Datum before);
	void		(*check_build_features) (Relation heap, Relation index);
	ambuild_function ambuild;
	ambuildempty_function ambuildempty;
	ambuildphasename_function ambuildphasename;
	aminsert_function aminsert;
	ambulkdelete_function ambulkdelete;
	amvacuumcleanup_function amvacuumcleanup;
	amcostestimate_function amcostestimate;
	ambeginscan_function ambeginscan;
	amrescan_function amrescan;
	amgetbitmap_function amgetbitmap;
	amgettuple_function amgettuple;
	amendscan_function amendscan;
	amcanreturn_function amcanreturn;
	ammarkpos_function ammarkpos;
	amrestrpos_function amrestrpos;
	void		(*flush_held) (void);
	Datum		(*track_trigger) (PG_FUNCTION_ARGS);
	void		(*track_reconcile) (Relation index);
	bool		tracks_addresses;
	bool		(*deletes_heard) (Relation index, Relation heap, Snapshot snap);
	Datum		(*sql) (SiftColSqlFn fn, FunctionCallInfo fcinfo);
	const struct SiftColJournalOps *journal;
	void		(*check) (struct SiftCheck *ck, Oid indexoid, bool heapallindexed);
} SiftColFormatOps;
typedef struct SiftColRelHeader
{
	const SiftColFormatOps *ops;
} SiftColRelHeader;
typedef struct SiftColScanHeader
{
	const SiftColFormatOps *ops;
} SiftColScanHeader;
extern const SiftColFormatOps sift_col_f1_ops;
extern const SiftColFormatOps *sift_col_ops(Relation index);
extern const SiftColFormatOps *sift_col_ops_of_major(uint16 major);
#endif
