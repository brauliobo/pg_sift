#ifndef SIFT_GUARD_H
#define SIFT_GUARD_H
#include "postgres.h"
#include "core/sift.h"

/* Runs body and moves an error that it raises to err. The state of the backend is then what it was on entry. */
extern SiftStatus sift_guard(void (*body) (void *), void *arg, SiftErrBuf *err);
/* Raises the error as the innermost entry would and catches it, so that err has the report of it. */
extern SiftStatus sift_status_report(Relation rel, SiftStatus st, SiftErrBuf *err);
/* Set while a Rust destructor runs in a reset: it must not call PostgreSQL. */
extern bool sift_in_destructor;
#ifdef SIFT_TESTING
extern SiftStatus sift_test_clean_up_in_a_report(SiftErrBuf *err);
#endif
#endif
