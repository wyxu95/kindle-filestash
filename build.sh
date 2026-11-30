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
fetch https://github.com/technolaaji/scribe-library scribe-library 7a87ae5b8be8b876ebdfd36a4c0a21b9439f7115
cd filestash
mkdir -p server/plugin/plg_backend_kindle
cp "$repo/backend/backend.go" server/plugin/plg_backend_kindle/
cat > server/plugin/index.go <<'GO'
package plugin
import (
 _ "github.com/mickael-kerjean/filestash/server/plugin/plg_backend_kindle"
 _ "github.com/mickael-kerjean/filestash/server/plugin/plg_starter_http"
)
GO
python3 - <<'PY'
import json
p='server/pkg/mime/mime.json'
with open(p) as f: data=json.load(f)
data.update(nbk='application/x-kindle-notebook',wav='audio/wave')
with open(p,'w') as f:json.dump(data,f)
PY
go generate ./server/pkg/env ./server/pkg/mime
CGO_ENABLED=0 GOOS=linux GOARCH=arm64 go build -trimpath -ldflags='-s -w' -o ../filestash-server ./cmd
cd ..
python3 "$repo/package-viewer.py" scribe-library kindle-notebook.zip
