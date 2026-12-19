# The bounds of the window executors at any work_mem: the ring of agg/window.c, the pending rows of agg/win/datebin.c and the carry of agg/win/carry.c stay within one palloc and spill past it.
TESTS    += agg/window agg/win/datebin agg/win/carry agg/win/partsort
AUTOSTUB += agg/window agg/win/datebin agg/win/carry agg/win/partsort
XFLAGS_agg/window       = -Wno-unused-function
LIB_agg/window          = agg/win/frame.c agg/win/dict.c agg/kern/hash.c agg/win/datebin.c
XFLAGS_agg/win/datebin  = -Wno-unused-function
XFLAGS_agg/win/carry    = -Wno-unused-function
XFLAGS_agg/win/partsort = -Wno-unused-function
