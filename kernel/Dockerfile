# カーネルのビルド用。digest は複数 CPU 共通の index を指す
FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979
RUN apt-get update \
  && apt-get install -y --no-install-recommends ca-certificates cmake g++ gcc make python3 xz-utils \
  && rm -rf /var/lib/apt/lists/*
