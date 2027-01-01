#!/bin/sh
set -eu
src=$(dirname "$0")
out=${1:-"$src/../target/launcher"}
mkdir -p "$out"
lib=${DEVKITPRO:?Set DEVKITPRO}/libogc
"${DEVKITPPC:-$DEVKITPRO/devkitPPC}/bin/powerpc-eabi-gcc" \
    -DGEKKO -mrvl -mcpu=750 -meabi -mhard-float -Os -Wall -Wextra -Werror \
    -I"$lib/include" "$src/menu.c" -L"$lib/lib/wii" -lwiiuse -lbte -logc -lm \
    -Wl,--gc-sections,--wrap=CONF_SaveChanges,--section-start,.init=0x80004000 \
    -Wl,-z,max-page-size=32 -s -o "$out/menu.elf"
cp "$out/menu.elf" "$src/menu.elf"
cargo run --locked --manifest-path "$src/../Cargo.toml" --release --example package-menu
