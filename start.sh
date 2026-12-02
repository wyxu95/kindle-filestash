#!/bin/sh
set -eu
app=/mnt/userstore/extensions/notebook-filestash
port=${1:-8090}
case "$port" in 8090|8093) ;; *) exit 2 ;; esac
cd "$app"
# The config file supplies the port if present; this install uses its environment default.
exec su -s /bin/sh -c "cd $app && exec setsid env GOMAXPROCS=2 FILESTASH_PORT=$port ./filestash" framework
