#!/bin/sh
set -eu
app=/mnt/userstore/extensions/notebook-filestash
port=${1:-8090}
case "$port" in 8090|8093) ;; *) exit 2 ;; esac
cd "$app"

# Start pure-Rust IPP Everywhere / AirPrint server on port 631 if installed and not already running.
if [ "${KINDLE_IPP_DISABLE:-0}" != "1" ] && [ -x "$app/kindle-ipp" ]; then
    if ! pidof kindle-ipp >/dev/null 2>&1; then
        if [ "$(id -u)" -eq 0 ] && [ -x /usr/sbin/setcap ]; then
            /usr/sbin/setcap cap_net_bind_service=+ep "$app/kindle-ipp" 2>/dev/null || true
        fi
        su -s /bin/sh -c "cd $app && setsid ./kindle-ipp </dev/null >/tmp/kindle-ipp.log 2>&1 &" framework || true
    fi
fi

# The config file supplies the port if present; this install uses its environment default.
exec su -s /bin/sh -c "cd $app && exec setsid env GOMAXPROCS=2 FILESTASH_PORT=$port ./filestash" framework
