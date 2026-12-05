#!/bin/sh
# Build editors/zed/grammars/lua.wasm - the prebuilt tree-sitter grammar Zed
# loads for the Iridium extension.
#
# Zed never compiles grammars for *installed* extensions: it only loads
# <extension>/grammars/<name>.wasm. Without that file the extension shows up
# in Zed but gets no highlighting. (The old EzScript package worked because it
# shipped its wasm.) Iridium reuses the Lua grammar named in
# editors/zed/extension.toml, so we compile that, with the same flags Zed
# uses for dev extensions (wasi-sdk clang, -fPIC -shared -Os).
#
# Requires: git, curl, tar. Downloads wasi-sdk to /tmp on first use; set
# WASI_SDK_PATH to reuse an existing install.
set -eu

repo=$(cd "$(dirname "$0")/.." && pwd)
toml=$repo/editors/zed/extension.toml
out=$repo/editors/zed/grammars/lua.wasm

url=$(sed -n '/^\[grammars.lua\]/,/^\[/{s/^repository *= *"\(.*\)"/\1/p}' "$toml" | head -n1)
rev=$(sed -n '/^\[grammars.lua\]/,/^\[/{s/^rev *= *"\(.*\)"/\1/p}' "$toml" | head -n1)
[ -n "$url" ] && [ -n "$rev" ] || { echo "no [grammars.lua] repository/rev in $toml" >&2; exit 1; }

src=${TMPDIR:-/tmp}/iridium-tree-sitter-lua
rm -rf "$src"
git clone --quiet "$url" "$src"
git -C "$src" checkout --quiet "$rev"

sdk=${WASI_SDK_PATH:-}
if [ -z "$sdk" ]; then
    if [ ! -d /tmp/wasi-sdk-34/bin ]; then
        tgz=/tmp/wasi-sdk-34.tar.gz
        [ -f "$tgz" ] || curl -fL -o "$tgz" \
            https://github.com/WebAssembly/wasi-sdk/releases/download/wasi-sdk-34/wasi-sdk-34.0-x86_64-linux.tar.gz
        rm -rf /tmp/wasi-sdk-34 /tmp/wasi-sdk-34-extract
        mkdir -p /tmp/wasi-sdk-34-extract
        tar -xzf "$tgz" -C /tmp/wasi-sdk-34-extract
        mv /tmp/wasi-sdk-34-extract/wasi-sdk-34.0-x86_64-linux /tmp/wasi-sdk-34
    fi
    sdk=/tmp/wasi-sdk-34
fi

mkdir -p "$(dirname "$out")"
"$sdk/bin/clang" -fPIC -shared -Os \
    -Wl,--export=tree_sitter_lua \
    -Wl,--max-memory=4294967296 \
    -o "$out" \
    -I "$src/src" \
    "$src/src/parser.c" \
    "$src/src/scanner.c"

head -c 4 "$out" | grep -q 'asm' || { echo "bad wasm output" >&2; exit 1; }
echo "built $out"
