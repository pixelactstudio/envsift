#!/bin/sh
# Installs the env file loaders that `cases.json` comes from: `install.sh <folder>`.
# Needs npm, python3, gem, composer, go and Docker Compose.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$1/php" "$1/go"
cd "$1"

npm install --prefix js --ignore-scripts --no-audit --no-fund --silent \
  dotenv@17.4.2 dotenv-expand@13.0.0 @next/env@16.5.3 vite@8.4.5 c12@4.0.0-rc.4 \
  @expo/env@2.6.0 @oven/bun-linux-x64@1.4.5 &
npm=$!
composer require --working-dir=php --no-interaction --no-scripts --no-plugins --quiet \
  vlucas/phpdotenv:5.8.1 symfony/dotenv:7.4.27 symfony/process:7.4.27 &
composer=$!
cp "$here"/go/* go
(cd go && go build -o read .) &
go=$!
python3 -m venv py
py/bin/pip install --quiet python-dotenv==1.2.4
gem install --install-dir gems --no-document --silent dotenv -v 3.2.0
wait "$npm"
wait "$composer"
wait "$go"
