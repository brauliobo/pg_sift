/*
 * Corrupted-blob fuzzer for the codec readers.
 *
 * Property: sift_blob_check() never reads outside its blob, and every blob it
 * accepts decodes (all cursors, operators, kernels, every ISA) without leaving
 * the blob or the cursor buffers, within a bounded number of steps, to strictly
 * increasing tids that match the stored count.  Run under ASan+UBSan:
 *
 *   fuzz [-s SEED] [-n ITERS] [-i ITER]    (-i replays one iteration)
 *
 * Every iteration derives its own PRNG state from (SEED, ITER).
 */
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <stdbool.h>
#include <stdint.h>

extern int sift_init(void);
extern bool sift_codec_sample(uint64_t seed, uint64_t iter, uint8_t *first_tf);

static long cur_iter, cur_seed;

static void on_alarm(int sig)
{
	(void)sig;
	dprintf(2, "HANG: seed %ld iteration %ld (replay: fuzz -s %ld -i %ld)\n", cur_seed, cur_iter, cur_seed, cur_iter);
	_exit(3);
}

int main(int argc, char **argv)
{
	long seed = 1, iters = 20000, only = -1, accepted = 0, rejected = 0;
	for (int i = 1; i + 1 < argc; i += 2)
		if (!strcmp(argv[i], "-s")) seed = atol(argv[i + 1]);
		else if (!strcmp(argv[i], "-n")) iters = atol(argv[i + 1]);
		else if (!strcmp(argv[i], "-i")) only = atol(argv[i + 1]);
	signal(SIGALRM, on_alarm);
	sift_init();
	uint8_t first_tf = 0;
	for (long it = only >= 0 ? only : 0; it < (only >= 0 ? only + 1 : iters); it++) {
		alarm(20);
		cur_seed = seed;
		cur_iter = it;
		if (sift_codec_sample(seed, it, &first_tf)) accepted++;
		else rejected++;
	}
	alarm(0);
	printf("fuzz: seed %ld, %ld accepted, %ld rejected, 0 failures\n", seed, accepted, rejected);
	return 0;
}
