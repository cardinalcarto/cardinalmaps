#!/bin/sh
# Compiles live_speed.cc against the static libvalhalla in the dev image.
set -e
cd /w
# Capture the compiler's output instead of piping it, so its exit status isn't lost.
if ! out=$(g++ -std=c++20 -O1 -w live_speed.cc -o live_speed \
	$(pkg-config --cflags libvalhalla) \
	/usr/local/lib/libvalhalla.a \
	-lz -lprotobuf-lite -lprime_server -lzmq -lspatialite -lsqlite3 -lluajit-5.1 -lgeos_c -lcurl -lssl -lcrypto -ltiff -llz4 -lpthread 2>&1); then
	printf '%s\n' "$out" | head -40
	exit 1
fi
ls -la live_speed
