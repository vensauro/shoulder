# The browser viewer page (web/), served by nginx. Put it behind a domain with
# HTTPS (Dokploy: a Domain on this service); share links open it.
#   docker build -f deploy/web.Dockerfile -t shoulder-web .
FROM rust:1-slim AS build
RUN rustup target add wasm32-unknown-unknown
WORKDIR /src
COPY web/crypto ./crypto
RUN cd crypto && cargo build --release --locked --target wasm32-unknown-unknown

FROM nginx:alpine
COPY web/index.html web/app.js web/crypto.js web/lang.js web/icon.png /usr/share/nginx/html/
COPY --from=build /src/crypto/target/wasm32-unknown-unknown/release/shoulder_crypto.wasm /usr/share/nginx/html/crypto.wasm
EXPOSE 80
