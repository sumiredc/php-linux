#!/usr/bin/env bash
set -euxo pipefail
cd "$(dirname "$0")/.."

test -f composer.lock # ないと、版を固定せずに入れてしまう
composer validate --strict
composer install --no-interaction --no-progress
vendor/bin/pint --test php
vendor/bin/phpstan analyse --no-progress
vendor/bin/phpunit
