# Standalone ASan/UBSan harness for the SiftQL module:
#   nice make -C tools/query
#   python3 tools/query/gen.py -n 100000 -o /tmp/q.copy && tools/query/harness /tmp/q.copy
include ../../test/common/rules.mk
PG_LIB := $(PGLIB) -L$(shell $(PG_CONFIG) --pkglibdir)
CFLAGS = -I../.. -O1 -g -fno-omit-frame-pointer -fsanitize=address,undefined -fno-sanitize-recover=all \
	$(SIFT_PREFIX_MAP) -ffp-contract=off -fwrapv -fno-strict-aliasing -Wall -Werror $(SIFT_INC) $(SIFT_TEST_INC) -I$(PGINC) $(SIFT_PGCPP) -D_GNU_SOURCE

HARNESS ?= harness
MODULE   = $(SRC)/bm25/query
OBJDIR   = $(HARNESS).obj
OBJS     = $(addprefix $(OBJDIR)/,harness.o pgshim.o mcxtshim.o xactshim.o query.o analyze.o match.o)
vpath %.c $(MODULE) $(COMMON)

$(HARNESS): $(OBJS)
	$(CC) $(CFLAGS) -o $@ $(OBJS) $(PG_LIB) -lpgcommon -lpgport $(SIFT_PGLIBS) -lm

$(OBJDIR)/%.o: %.c Makefile $(COMMON)/rules.mk
	@mkdir -p $(@D)
	$(CCACHE) $(CC) $(CFLAGS) -MMD -MP -c -o $@ $<

-include $(OBJS:.o=.d)

clean:
	rm -rf $(HARNESS) $(OBJDIR)

.PHONY: clean
