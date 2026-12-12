# The chunk codec of col/codec on pool threads (the cpu module is test/common/cpushim.c) and the decoders under it.
CODEC_SRC = col/codec/codec.c col/codec/filter.c col/codec/get.c col/codec/policy.c col/codec/write.c col/codec/parse.c col/codec/blob.c \
            col/codec/cold.c col/codec/kern.c col/codec/avx2.c col/codec/avx512.c col/codec/neon.c col/compress.c col/fsst.c col/codec/a.c \
            bm25/kernels/kernels.c bm25/kernels/avx2.c bm25/kernels/avx512.c bm25/kernels/neon.c bm25/analyze/analyze.c bm25/analyze/config.c \
            bm25/analyze/stem.c bm25/bitmap/scalar.c
CPU       = $(B)/cpushim.o

TESTS += col/codec/chunk col/codec/decoders
LIB_col/codec/chunk    = core/par/arena.c $(CODEC_SRC)
FX_col/codec/chunk     = $(CPU)
LIB_col/codec/decoders = core/par/arena.c col/fsst.c col/compress.c
TESTS += col/fsst
LIB_col/fsst = core/par/arena.c col/fsst.c

TESTS += col/codec/basic
LIB_col/codec/basic = $(CODEC_SRC) core/par/arena.c
FX_col/codec/basic  = $(CPU)
TESTS += col/codec/range
LIB_col/codec/range = $(LIB_col/codec/basic)
FX_col/codec/range  = $(CPU)
TESTS += col/codec/simd
LIB_col/codec/simd  = $(LIB_col/codec/basic)
FX_col/codec/simd   = $(CPU)

ENC_SRC = col/f1/enc/enc.c col/f1/chunk.c col/f1/unit.c col/f1/ver.c col/f1/ctest.c col/f1/unit_find.c col/schema.c \
          $(wildcard $(SRC)/col/f1/batch/*.c $(SRC)/col/f1/dict/*.c)
ENC_LIB = $(LIB_col/codec/basic) $(patsubst $(SRC)/%,%,$(ENC_SRC)) \
          col/f1/kern/kern.c col/f1/kern/avx2.c col/f1/kern/avx512.c col/f1/kern/neon.c \
          bm25/bitmap/avx2.c bm25/bitmap/avx512.c bm25/bitmap/neon.c
ENC_TEST = $(B)/col/codec/enc/gen.o

TESTS += col/codec/enc/roundtrip col/codec/enc/sizes
AUTOSTUB += col/codec/enc/roundtrip col/codec/enc/sizes
LIB_col/codec/enc/roundtrip = $(ENC_LIB)
LIB_col/codec/enc/sizes     = $(ENC_LIB)
FX_col/codec/enc/roundtrip  = $(CPU) $(ENC_TEST) $(addprefix $(B)/col/codec/enc/,schema.o batch.o chunk.o record.o)
FX_col/codec/enc/sizes      = $(CPU) $(ENC_TEST)
TESTS += col/codec/enc/wide
AUTOSTUB += col/codec/enc/wide
LIB_col/codec/enc/wide = $(ENC_LIB)
FX_col/codec/enc/wide  = $(CPU)

TESTS    += col/f1/setsum
AUTOSTUB += col/f1/setsum
LIB_col/f1/setsum = col/f1/setsum.c col/f1/point.c
