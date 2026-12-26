#!/bin/sh
set -eu
repo=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
mkdir -p "$repo/build"
cd "$repo/build"

fetch() {
    if [ ! -d "$2/.git" ]; then git init -q "$2"; fi
    git -C "$2" fetch -q --depth 1 "$1" "$3"
    git -C "$2" checkout -q --detach FETCH_HEAD
}

fetch https://github.com/mickael-kerjean/filestash filestash f8b026614643161be867838fe4dee4e1a797c8e4
fetch https://github.com/seapy/kindle-cli kindle-cli-src 4972fce902ca6795e08f8f8738606787e3bfb86a
fetch https://github.com/zacharydenton/boko boko 9ac23f67a51e6911125a78fc0f876c8367388f3d

# Apply the host-import patch to pinned boko and build the pure-Rust WASM module.
git -C boko restore -- Cargo.toml src/kfx/metadata.rs src/util.rs src/export/kfx/mod.rs src/export/kfx/resources.rs
git -C boko apply "$repo/patches/boko-wasm.patch"
cargo build --manifest-path "$repo/wasm/Cargo.toml" --target wasm32-unknown-unknown --release
cp "$repo/wasm/target/wasm32-unknown-unknown/release/kindle_wasm.wasm" "$repo/build/kindle_wasm.wasm"

# Build kindle-cli fallback converter for non-browser EPUB uploads.
(cd kindle-cli-src && CGO_ENABLED=0 GOOS=linux GOARCH=arm64 go build -trimpath -ldflags='-s -w' -o ../kindle-cli .)

# Build Filestash server with embedded Rust WASM assets and upload/viewer patches.
cd filestash
git restore -- public/assets/pages/filespage/ctrl_upload.js public/assets/pages/filespage/model_files.js public/assets/pages/filespage/model_virtual_layer.js server/pkg/mime/mime.json
git apply "$repo/patches/kindle-wasm-upload.patch"
mkdir -p public/assets/kindle
cp "$repo/build/kindle_wasm.wasm" public/assets/kindle/kindle_wasm.wasm
cp "$repo/frontend/kindle_worker.js" public/assets/kindle/kindle_worker.js
mkdir -p server/plugin/plg_backend_kindle
rm -f server/plugin/plg_backend_kindle/*.go
cp "$repo"/backend/*.go server/plugin/plg_backend_kindle/
cat > server/plugin/index.go <<'GO'
package plugin
import (
 _ "github.com/mickael-kerjean/filestash/server/plugin/plg_backend_kindle"
 _ "github.com/mickael-kerjean/filestash/server/plugin/plg_starter_http"
)
GO
# Register Kindle MIME types without requiring Python.
sed -i.bak 's/}$/, "nbk": "application\/x-kindle-notebook", "kfx": "application\/x-kfx-ebook"}/' server/pkg/mime/mime.json
rm -f server/pkg/mime/mime.json.bak
go generate ./server/pkg/env ./server/pkg/mime
CGO_ENABLED=0 GOOS=linux GOARCH=arm64 go build -trimpath -ldflags='-s -w' -o ../filestash-server ./cmd
cd ..

# Package the lightweight browser notebook viewer plugin (no Pyodide / Python).
pdf_tgz="$repo/build/pdf-lib-1.17.1.tgz"
pdf_sha512="57f9a9c890284ec3787273f7d6f734c1f340d7ea76d1ebeaaa76a9d0a2e8454374624fe9df0379d83384b0be2804570b75befa865a4a3edcc9220a3aee3fd72f"
if [ ! -f "$pdf_tgz" ]; then
    curl -fsSL https://registry.npmjs.org/pdf-lib/-/pdf-lib-1.17.1.tgz -o "$pdf_tgz"
fi
got_sha512=$(shasum -a 512 "$pdf_tgz" | awk '{print $1}')
if [ "$got_sha512" != "$pdf_sha512" ]; then
    echo "pdf-lib integrity check failed" >&2
    exit 1
fi
stage="$repo/build/viewer-stage"
rm -rf "$stage" "$repo/build/kindle-notebook.zip"
mkdir -p "$stage"
cp "$repo"/viewer/* "$stage/"
# Content-hash the viewer entrypoint so Filestash's 30-day plugin asset cache busts on upgrades.
viewer_hash=$(shasum -a 256 "$stage/viewer.js" | awk '{print substr($1, 1, 8)}')
mv "$stage/viewer.js" "$stage/viewer.$viewer_hash.js"
sed -i.bak "s/\"viewer\.js\"/\"viewer.$viewer_hash.js\"/" "$stage/manifest.json"
rm -f "$stage/manifest.json.bak"
tar -xzf "$pdf_tgz" -C "$stage" --strip-components=2 package/dist/pdf-lib.esm.min.js
mv "$stage/pdf-lib.esm.min.js" "$stage/pdf-lib.js"
tar -xzf "$pdf_tgz" -C "$stage" --strip-components=1 package/LICENSE.md
mv "$stage/LICENSE.md" "$stage/LICENSE-pdf-lib.md"
(cd "$stage" && zip -q -r "$repo/build/kindle-notebook.zip" .)
rm -rf "$stage"
