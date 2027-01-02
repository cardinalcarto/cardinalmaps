FROM docker.io/library/rust:1.98-trixie AS build
WORKDIR /src
COPY crates/sharing_identity crates/sharing_identity
COPY delivery_service delivery_service
RUN cargo build --release --locked --manifest-path delivery_service/Cargo.toml

# The migration init container uses psql to grant access to the runtime role.
FROM docker.io/library/postgres:18-trixie
COPY --from=build /src/delivery_service/target/release/delivery_service /usr/local/bin/
COPY delivery_service/runtime-grants.sql /opt/maps/runtime-grants.sql
USER 999:999
ENTRYPOINT ["/usr/local/bin/delivery_service"]
