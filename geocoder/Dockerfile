# Build from the repository root. Keep the existing Airmail image available for rollback.
FROM docker.io/library/rust:1.98-trixie AS build
RUN apt-get update && apt-get install -y --no-install-recommends clang cmake pkg-config
WORKDIR /src
COPY airmail/ airmail/
COPY geocoder/Cargo.toml geocoder/Cargo.lock geocoder/
COPY geocoder/src/ geocoder/src/
RUN cargo build --release --locked --manifest-path geocoder/Cargo.toml --bin cardinal-geocoder

FROM docker.io/library/debian:trixie-slim
# cardinal_backend runs its download.sh first. That wrapper also needs curl,
# jq, find and mknod for release cleanup, older manifests and loop devices.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl jq mount python3 \
 && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/geocoder/target/release/cardinal-geocoder /usr/local/bin/
COPY publish/src/cardinal_publish/geocoder_archive.py /usr/local/bin/
COPY --chmod=755 geocoder/unpack.py /usr/local/bin/geocoder-entrypoint
EXPOSE 3000
ENTRYPOINT ["/usr/local/bin/geocoder-entrypoint"]
