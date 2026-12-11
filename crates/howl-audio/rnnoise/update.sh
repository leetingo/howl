#!/bin/sh
# Regenerates the vendored RNNoise in this folder from an upstream release:
# the C files build.rs compiles, the headers they include, COPYING, and
# weights.bin, the model as a blob for rnnoise_model_from_buffer.
# Usage: crates/howl-audio/rnnoise/update.sh
set -eu

VERSION=0.2
SHA256=90fce4b00b9ff24c08dbfe31b82ffd43bae383d85c5535676d28b0a2b11c0d37
URL=https://github.com/xiph/rnnoise/releases/download/v$VERSION/rnnoise-$VERSION.tar.gz

SOURCES="denoise.c rnn.c pitch.c kiss_fft.c celt_lpc.c nnet.c nnet_default.c
parse_lpcnet_weights.c rnnoise_tables.c x86/x86_dnn_map.c
x86/nnet_sse4_1.c x86/nnet_avx2.c"
HEADERS="_kiss_fft_guts.h arch.h celt_lpc.h common.h cpu_support.h denoise.h
kiss_fft.h nnet.h nnet_arch.h opus_types.h pitch.h rnn.h rnnoise_data.h vec.h
vec_avx.h vec_neon.h x86/x86_arch_macros.h x86/dnn_x86.h x86/x86cpu.h"

here=$(cd "$(dirname "$0")" && pwd)
# The new tree is built next to the old one and swapped in by renames on the
# same file system only once every step has succeeded.
work=$(mktemp -d "$here/.update.XXXXXX")
trap 'rm -rf "$work"' EXIT

curl -sSLf -o "$work/rnnoise.tar.gz" "$URL"
echo "$SHA256  $work/rnnoise.tar.gz" | shasum -a 256 -c -
tar -xzf "$work/rnnoise.tar.gz" -C "$work"
up=$work/rnnoise-$VERSION
new=$work/new

mkdir -p "$new/include" "$new/src/x86"
cp "$up/COPYING" "$new/"
cp "$up/include/rnnoise.h" "$new/include/"
for f in $SOURCES $HEADERS; do cp "$up/src/$f" "$new/src/$f"; done

# The generated rnnoise_data.c holds the model as 140k lines of C arrays.
# With USE_WEIGHTS_FILE only its head and init_rnnoise compile, so keep those.
awk '/^#ifndef USE_WEIGHTS_FILE/ { exit } { print }' "$up/src/rnnoise_data.c" >"$new/src/rnnoise_data.c"
awk '/^#ifndef DUMP_BINARY_WEIGHTS/ { on = 1 } on { print }' "$up/src/rnnoise_data.c" >>"$new/src/rnnoise_data.c"

# common.h offers rnnoise_alloc and rnnoise_free as the allocation hook, but
# no RNNoise file calls them: ../alloc.h is the hook that works.
awk '/RNNoise wrapper for malloc/ { skip = 2 } skip && /^#endif/ { skip--; next } !skip { print }' \
    "$up/src/common.h" >"$new/src/common.h"
if grep -q rnnoise_alloc "$new/src/common.h"; then
    echo "update.sh: common.h changed upstream; update the wrapper removal" >&2
    exit 1
fi

# Release 0.2 includes os_support.h from its NEON and generic paths but does
# not ship it; those paths need only OPUS_CLEAR from it.
cat >"$new/src/os_support.h" <<'H'
/* Written by update.sh: RNNoise 0.2 includes this file but does not ship it. */
#ifndef OS_SUPPORT_H
#define OS_SUPPORT_H
#include "common.h"
#define OPUS_CLEAR(dst, n) RNN_CLEAR(dst, n)
#endif
H

# Upstream's dump_weights_blob: it writes the arrays of the full
# rnnoise_data.c in the format parse_weights reads.
cc -O1 -DDUMP_BINARY_WEIGHTS -I"$up/include" -I"$up/src" "$up/src/write_weights.c" -o "$work/dump_weights_blob" -lm
(cd "$work" && ./dump_weights_blob)
cp "$work/weights_blob.bin" "$new/weights.bin"

for f in include src COPYING weights.bin; do
    if [ -e "$here/$f" ]; then mv "$here/$f" "$work/old-$f"; fi
    mv "$new/$f" "$here/$f"
done
