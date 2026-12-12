FROM rust:1 AS build
WORKDIR /src
COPY . .
RUN cargo build --release -p tdm

FROM debian:stable-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --create-home --uid 10001 tdm
COPY --from=build /src/target/release/tdm /usr/local/bin/tdm
USER tdm
ENV TDM_DATA_DIR=/data
VOLUME /data
EXPOSE 8080
HEALTHCHECK --interval=60s --timeout=5s CMD ["tdm", "healthcheck"]
# Listening on all interfaces requires TDM_PASSWORD; the container refuses to start without it.
CMD ["tdm", "run", "--listen", "0.0.0.0:8080"]
