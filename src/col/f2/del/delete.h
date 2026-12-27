/*
 * col/delete.h - deleting rows by TID (format major 2): a handful goes to the pending buffer of the partition (no part is read), a bulk goes through the TID indexes of the parts
 * to new deletion vectors, committed in one change of the manifest. A fold resolves what the buffer holds the same way.
 */
#ifndef SIFT_DELETE_H
#define SIFT_DELETE_H

#include "core/host.h"

#include "col/f2/del/delvec.h"
#include "col/f2/l0/slab.h"
#include "col/f2/del/pend.h"

#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_col_del_fold_gate;	/* sift.test_col_del_fold_gate */
#define SIFT_DEL_FOLD_GATE() sift_test_hold(sift_test_col_del_fold_gate)
#else
#define SIFT_DEL_FOLD_GATE() ((void) 0)
#endif

#endif							/* SIFT_DELETE_H */
