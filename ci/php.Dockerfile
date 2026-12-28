# ci/php-docker.sh 用。対応する最も低い版の PHP を使う。
# ランナーの PHP は 8.3 と限らない。Alpine のパッケージには FFI があり、拡張のビルドがいらない
FROM alpine:3.25
RUN apk add --no-cache bash php83 php83-ctype php83-curl php83-dom php83-ffi php83-fileinfo \
    php83-iconv php83-mbstring php83-openssl php83-phar php83-simplexml php83-tokenizer \
    php83-xml php83-xmlwriter \
  && ln -sf php83 /usr/bin/php
COPY --from=composer/composer:2.11.4-bin /composer /usr/local/bin/composer
