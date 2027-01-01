#!/bin/sh
set -eu
src=$(dirname "$0")
out=${1:-"$src/../target/launcher"}
mkdir -p "$out"
lld=$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/rust-lld
clang --target=powerpc-none-eabi -mcpu=750 -ffreestanding -fno-builtin -Os -Wall -Wextra -Werror -c "$src/menu.c" -o "$out/menu.o"
"$lld" -flavor gnu -m elf32ppc -s -z max-page-size=32 -T "$src/menu.ld" "$out/menu.o" -o "$src/menu.elf"
