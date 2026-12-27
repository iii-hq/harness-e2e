#!/bin/sh
set -e
cd "$(dirname "$0")/.."
mkdir -p .build
go build -o .build/lookout-metrics .
exec ./.build/lookout-metrics
