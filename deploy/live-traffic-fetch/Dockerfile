# valinor-live-traffic-fetch, the central live traffic fetcher (see README.md).
# Build it with the valinor workspace as the context, from the repository's root:
#
#   podman build -f deploy/live-traffic-fetch/Dockerfile -t cardinal-live-traffic-fetch valinor
#
# It needs no files at run time: TLS trust roots are compiled in.
FROM docker.io/library/rust:1.98-trixie AS build

WORKDIR /src
COPY . .
RUN cargo build --release --locked -p valinor-live-traffic-fetch

FROM docker.io/library/debian:trixie-slim

COPY --from=build /src/target/release/valinor-live-traffic-fetch /usr/local/bin/valinor-live-traffic-fetch

USER 65534:65534
ENV RUST_LOG=info
ENTRYPOINT ["valinor-live-traffic-fetch"]
