# The regress tests the release library cannot run, one file of scripts/build/testing-regress/ for each area: one name or % pattern per line, in byte order
# (LC_ALL=C sort) inside each block; a new test goes in its place, so that two branches adding tests merge without a conflict (scripts/check/testing-regress.sh).
TESTING_REGRESS =
include $(wildcard $(dir $(lastword $(MAKEFILE_LIST)))testing-regress/*.mk)
