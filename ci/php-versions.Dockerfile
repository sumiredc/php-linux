# ci/php-docker.sh --php 用。VERSION (例: 8.6-zts) と同じ名前の段を使う。
# FPM のテストは 8.5 (NTS) と 8.6 (ZTS) で動かすため、この 2 つは CLI も入っている FPM のイメージにする。
# 8.6 の公式イメージは cli も fpm も ZTS で、NTS は nts だけ
ARG VERSION
FROM php:8.3-cli@sha256:19b402dd653a148ab6f93d2d7e001d17dab084563d6236c357539e105947e6be AS php8.3-nts
FROM php:8.3-zts@sha256:5915f6734bede57d12204832862a13241f217d7764de3fcb6b88b06e5b9d8353 AS php8.3-zts
FROM php:8.4-cli@sha256:d651ca5519da2540f5c7c90488f6e6296a8a768abe6d379a6f53b73d5c413b89 AS php8.4-nts
FROM php:8.4-zts@sha256:b9514aea395348d7ceeb7a0e9350457c2cc8c8e8ff01f90216772c29acece43c AS php8.4-zts
FROM php:8.5-fpm@sha256:e4a0ce80fc551507e3cd4181d23bb29f6fcc7dd1e03421126abe57a5603320a2 AS php8.5-nts
FROM php:8.5-zts@sha256:c48539d87533b65640dd032f6ade448882bb107fbb8f4e6dbd9d33cc07fbcf7d AS php8.5-zts
FROM php:8.6-nts@sha256:81ac9db135b8c8772ca54b4251176aa5faf94ae212c24a5b9accf92836db0800 AS php8.6-nts
FROM php:8.6-fpm@sha256:cc26e15a96c62e9851b836c8f4ebf275092f6c0ae7205b0b768dbb281396b7e7 AS php8.6-zts

FROM php${VERSION}
# mbstring は、8.6 の公式イメージにはない。
# php.ini-production は非推奨の警告を隠すため、テストが起動する PHP と FPM でも見えるように戻す
RUN apt-get update \
  && apt-get install -y --no-install-recommends libcap2-bin libffi-dev libonig-dev unzip \
  && rm -rf /var/lib/apt/lists/* \
  && docker-php-ext-install -j2 ffi pcntl $(php -m | grep -qx mbstring || echo mbstring) \
  && cp "$PHP_INI_DIR/php.ini-production" "$PHP_INI_DIR/php.ini" \
  && echo 'error_reporting = E_ALL' >"$PHP_INI_DIR/conf.d/zz-tests.ini"
# ここから下は ci/php-vm.Dockerfile と同じ
RUN if [ -e /usr/local/sbin/php-fpm ]; then chmod u+s /usr/local/sbin/php-fpm; fi
RUN cp /usr/bin/perl /usr/local/bin/perl-ptrace \
  && setcap cap_sys_ptrace,cap_dac_override+ep /usr/local/bin/perl-ptrace
ENV SANDBOX_PRIVILEGED_PERL=/usr/local/bin/perl-ptrace
COPY --from=composer/composer:2.11.4-bin@sha256:d3e0428ae2845c9a97ffc106720a3eacd8316729f976b760b29c226a84fce6af /composer /usr/local/bin/composer
