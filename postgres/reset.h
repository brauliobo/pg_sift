#ifndef SIFT_RESET_H
#define SIFT_RESET_H
#include "core/host.h"

#ifdef SIFT_TESTING
/* The registration that fails: 1 is the next one. Counts down, and stays 0 after it. */
extern int	sift_test_fail_on_reset;
#endif
/* Runs release(arg) once, when cx is reset or deleted, with interrupts held. Register before you take what release gives back.
   A reset cannot fail: an error of release is a warning, and fails the next guard when the transaction goes on. So release gives
   back everything it can before it raises. */
extern void sift_on_reset(MemoryContext cx, MemoryContextCallbackFunction release, void *arg);
/* A value that its memory context drops, unless it was dropped or disarmed (ptr = NULL) before. */
typedef struct SiftRsOwned
{
	void	   *ptr;
	void		(*drop_fn) (void *ptr);
} SiftRsOwned;
extern SiftRsOwned *sift_rs_own(MemoryContext cx, void *ptr, void (*drop_fn) (void *));
extern void sift_rs_owned_drop(SiftRsOwned *slot);
#endif
