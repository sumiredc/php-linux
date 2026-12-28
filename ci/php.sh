#!/usr/bin/env bash
set -euxo pipefail
cd "$(dirname "$0")/.."

composer validate --strict
composer install --no-interaction --no-progress
vendor/bin/pint --test php
vendor/bin/phpstan analyse --no-progress
vendor/bin/phpunit
