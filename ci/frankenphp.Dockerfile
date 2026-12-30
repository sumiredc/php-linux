# ci/php-docker.sh --frankenphp 用。VERSION は PHP の版で、同じ名前の段を使う。
# 対応する最も低い版と、FFI の呼び出し中の時間切れで PHP ごと落ちる 8.5 以上のうち、最も新しい版で動かす。
# PHP は全て ZTS。CLI の PHP も入っていて、PHPUnit はそれで動かす
ARG VERSION
FROM dunglas/frankenphp:1.14.3-php8.3.38@sha256:2dcf2af5ffa289dd7914f8b2213649aeed4f04d39fa01d177803508a5f413750 AS frankenphp8.3
FROM dunglas/frankenphp:1.14.3-php8.6.1@sha256:277a8773f66749cf56f64d645ac9277797dd9c7c7cc728f4c66eee5bc860143e AS frankenphp8.6

FROM frankenphp${VERSION}
# php.ini-production は非推奨の警告を隠すため、見えるように戻す (ci/php-versions.Dockerfile と同じ)
RUN apt-get update \
  && apt-get install -y --no-install-recommends libffi-dev libonig-dev unzip \
  && rm -rf /var/lib/apt/lists/* \
  && docker-php-ext-install -j2 ffi $(php -m | grep -qx mbstring || echo mbstring) \
  && cp "$PHP_INI_DIR/php.ini-production" "$PHP_INI_DIR/php.ini" \
  && echo 'error_reporting = E_ALL' >"$PHP_INI_DIR/conf.d/zz-tests.ini"
COPY --from=composer/composer:2.11.4-bin@sha256:d3e0428ae2845c9a97ffc106720a3eacd8316729f976b760b29c226a84fce6af /composer /usr/local/bin/composer
