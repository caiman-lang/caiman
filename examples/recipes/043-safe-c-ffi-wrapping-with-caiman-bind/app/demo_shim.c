// The C side of the recipe's binding: the two symbols the `@foreign` declarations name.
#include <stdint.h>

int64_t demo_add(int64_t a, int64_t b) { return a + b; }

void demo_close(void *handle) { (void)handle; }
