# ci/php-docker.sh 用。対応する最も低い版の PHP を使う。
# ランナーの PHP は 8.3 と限らない。Alpine のパッケージには FFI があり、拡張のビルドがいらない
FROM alpine:3.25@sha256:deacde40308b959536d03736c06b3d40e090189155a25fe244ec5c606cf9dc2e
RUN apk add --no-cache bash php83 php83-ctype php83-curl php83-dom php83-ffi php83-fileinfo \
    php83-iconv php83-mbstring php83-openssl php83-phar php83-simplexml php83-tokenizer \
    php83-xml php83-xmlwriter \
  && ln -sf php83 /usr/bin/php
COPY --from=composer/composer:2.11.4-bin@sha256:d3e0428ae2845c9a97ffc106720a3eacd8316729f976b760b29c226a84fce6af /composer /usr/local/bin/composer
