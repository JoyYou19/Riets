FROM node:24-bookworm-slim AS ui
WORKDIR /ui
COPY web-ui/package.json web-ui/package-lock.json ./
RUN npm ci
COPY web-ui/ ./
RUN npm run build
FROM rust:1-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends cmake && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
COPY --from=ui /ui/dist web-ui/dist
RUN cargo build --release --locked -p corelamo

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates libssl3 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home corelamo \
    && install -d -o corelamo -g corelamo /data
COPY --from=build /src/target/release/corelamo /usr/local/bin/corelamo
COPY LICENSE /usr/share/doc/corelamo/LICENSE
USER corelamo
WORKDIR /data
VOLUME /data
EXPOSE 6006
ENTRYPOINT ["corelamo"]
CMD ["--root-path", "/data", "--host", "0.0.0.0"]
