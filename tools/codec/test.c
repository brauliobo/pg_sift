#include <stdint.h>
#include <stdlib.h>

extern void sift_codec_properties(uint32_t iterations);

int main(int argc, char **argv)
{
	sift_codec_properties(argc > 1 ? strtoul(argv[1], NULL, 10) : 3000);
	return 0;
}
