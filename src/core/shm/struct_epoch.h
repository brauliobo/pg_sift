#ifndef SIFT_STRUCT_EPOCH_H
#define SIFT_STRUCT_EPOCH_H

#include "core/host.h"

extern bool sift_struct_epoch_enter(void);
extern void sift_struct_epoch_leave(void);
extern bool sift_struct_epoch_attach(void);
extern uint64 sift_struct_epoch_advance(uint64 persisted);
extern uint64 sift_struct_epoch_floor(void);

#endif
