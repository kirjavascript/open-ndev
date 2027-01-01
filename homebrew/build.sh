#!/bin/sh
set -eu
src=$(dirname "$0")
out=${1:-"$src/../target/homebrew"}
mkdir -p "$out"
lib=${DEVKITPRO:?Set DEVKITPRO}/libogc
"${DEVKITPPC:-$DEVKITPRO/devkitPPC}/bin/powerpc-eabi-gcc" \
    -DGEKKO -mrvl -mcpu=750 -meabi -mhard-float -Os -Wall -Wextra -Werror \
    -I"$lib/include" "$src/example.c" "$src/telemetry.c" -L"$lib/lib/wii" -logc -lm \
    -Wl,--gc-sections,--section-start,.init=0x80004000 -Wl,-z,max-page-size=32 \
    -s -o "$out/telemetry.elf"
