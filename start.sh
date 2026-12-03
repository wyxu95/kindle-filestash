#!/bin/sh
set -eu
app=/mnt/userstore/extensions/notebook-filestash
port=${1:-8090}
case "$port" in 8090|8093) ;; *) exit 2 ;; esac
cd "$app"
# Allow framework (group javausers) to delete recordings created by voicetranscriptiond.
if [ "$(id -u)" -eq 0 ] && [ -d /mnt/userstore/edata/documents/Recordings ]; then
    chmod -R g+w /mnt/userstore/edata/documents/Recordings 2>/dev/null || true
fi
# The config file supplies the port if present; this install uses its environment default.
exec su -s /bin/sh -c "cd $app && exec setsid env GOMAXPROCS=2 FILESTASH_PORT=$port ./filestash" framework
