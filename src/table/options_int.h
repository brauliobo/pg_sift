#ifndef SIFT_TABLE_OPTIONS_INT_H
#define SIFT_TABLE_OPTIONS_INT_H

#include "access/genam.h"

typedef void (*SiftTblOptionVisit)(const char *name, const char *value, void *arg);

extern Oid sift_tbl_config_relid(void);
extern SysScanDesc sift_tbl_config_scan(Relation cfg, Oid relid, bool missing_index_ok);
extern void sift_tbl_read_rows(Oid relid, bool missing_index_ok, SiftTblOptionVisit visit, void *arg);
extern void sift_tbl_opt_invalidate(Oid relid);
extern Datum sift_tbl_option_names_array(const char *const *names, int n);

#endif
