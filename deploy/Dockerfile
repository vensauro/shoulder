# Relay server only: no GUI, audio or ffmpeg needed.
#   docker build -f deploy/Dockerfile -t shoulder-relay .
#   docker run -d --name shoulder --restart unless-stopped -p 4433:4433/udp \
#     -v shoulder-data:/data -e SHOULDER_PASSWORD=change-me \
#     -e SHOULDER_PUBLIC=play.example.com shoulder-relay
FROM rust:1-slim AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --no-default-features

FROM debian:trixie-slim
COPY --from=build /src/target/release/shoulder /usr/local/bin/shoulder
ENV SHOULDER_DATA=/data
VOLUME /data
EXPOSE 4433/udp
ENV SHOULDER_LISTEN=0.0.0.0:4433
ENTRYPOINT ["shoulder", "serve"]
