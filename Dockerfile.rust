# The Rust server (ADR 20261220-17) and the Dioxus web build, for Cloud Run (README-cloudrun.md).
#
# The web build is not made here: build it first with crates/app/build-web.sh (the dx that the e2e suite
# ran against), which leaves it in target/dx/app/release/web/public. WASM and JS do not depend on the
# build machine, so a bundle built on macOS serves as is. `gcloud builds submit --config cloudbuild.yaml`
# does the rest; .gcloudignore uploads that one directory of target/.
#
# Edition 2024 with let-chains needs Rust 1.88 or newer.
FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
# [patch.crates-io] in Cargo.toml points here; cargo will not resolve the workspace without it.
COPY patches/ patches/
COPY crates/ crates/
RUN cargo build --release --locked -p server

# distroless/cc: glibc and libgcc for the binary, no shell. TLS is rustls with bundled roots.
FROM gcr.io/distroless/cc-debian12:nonroot
WORKDIR /app
COPY --from=build /src/target/release/server /app/server
COPY target/dx/app/release/web/public/ /app/dist/
ENV STATIC_DIR=/app/dist \
    ASPNETCORE_ENVIRONMENT=Production
EXPOSE 8080
ENTRYPOINT ["/app/server"]
