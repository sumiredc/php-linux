# ci/php-docker.sh --vm 用。対応する最も低い版の PHP を使う。
# .so とワーカーは glibc で動くため、ci/php.Dockerfile の Alpine では使えない。公式の PHP イメージには
# FFI がなく、拡張のビルドがいるため、FFI 入りのパッケージがある Ubuntu を使う。
# テストは一般ユーザーで動くが、FPM だけは本番と同じく root で起動し、www-data に切り替えさせる (setuid)
FROM ubuntu:24.04@sha256:541f4bc68ba6724c7bbf055e3f8e9fd1be134f690a5521a22e7904249ed82f09
RUN apt-get update \
  && apt-get install -y --no-install-recommends ca-certificates libcap2-bin php8.3-cli php8.3-fpm php8.3-mbstring php8.3-xml unzip \
  && rm -rf /var/lib/apt/lists/* \
  && chmod u+s /usr/sbin/php-fpm8.3
ENV SANDBOX_FPM=php-fpm8.3
# ci/inspect-process.pl 用
RUN cp /usr/bin/perl /usr/local/bin/perl-ptrace \
  && setcap cap_sys_ptrace,cap_dac_override+ep /usr/local/bin/perl-ptrace
ENV SANDBOX_PRIVILEGED_PERL=/usr/local/bin/perl-ptrace
COPY --from=composer/composer:2.11.4-bin@sha256:d3e0428ae2845c9a97ffc106720a3eacd8316729f976b760b29c226a84fce6af /composer /usr/local/bin/composer
