#ifndef SIFT_TABLE_UTILITY_BUILD_H
#define SIFT_TABLE_UTILITY_BUILD_H

extern void sift_tbl_wake_built_index(Oid oid);
extern void sift_tbl_track_reindex_build(Oid oid, bool concurrent);
extern bool sift_tbl_wake_reindex_begin(void);
extern void sift_tbl_wake_reindex_end(void);

#endif
