/* build.rs includes this before every RNNoise source. RNNoise calls the C
   allocator directly and never checks for NULL, so these route each call to
   Rust's allocator in denoise.rs, which aborts rather than return NULL.
   stdlib.h comes first so that its own declarations keep their names. */
#ifndef HOWL_RNNOISE_ALLOC_H
#define HOWL_RNNOISE_ALLOC_H
#include <stdlib.h>
void *howl_rnnoise_malloc(size_t size);
void *howl_rnnoise_calloc(size_t n, size_t size);
void *howl_rnnoise_realloc(void *ptr, size_t size);
void howl_rnnoise_free(void *ptr);
#define malloc(size) howl_rnnoise_malloc(size)
#define calloc(n, size) howl_rnnoise_calloc(n, size)
#define realloc(ptr, size) howl_rnnoise_realloc(ptr, size)
#define free(ptr) howl_rnnoise_free(ptr)
#endif
