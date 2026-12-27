/*
 * col/f1/order/sort.h - the rows of a merge that do not fit maintenance_work_mem, sorted in the order the merge reads (col/f1/order/sort.c)
 */
#ifndef SIFT_COL_ORDER_SORT_H
#define SIFT_COL_ORDER_SORT_H

#include "col/f1/enc/enc.h"

#ifdef SIFT_TESTING
extern int64 sift_test_cut_sort_rows;	/* sift._test_col_cut_sorts(): the rows the merges of this backend sorted by a sort, and the kB of temporary files it used */
extern int64 sift_test_cut_sort_disk_kb;
extern int64 sift_test_cut_sort_cut;	/* ... and the rows of an input a window of the merge cut, which the sort did not take */
#endif

#endif							/* SIFT_COL_ORDER_SORT_H */
