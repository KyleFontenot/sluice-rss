# Sluice developer tasks. Deployment is in deploy/README.md.

IMAGE ?= localhost/sluice-rss:latest

.PHONY: help check test run image

help:
	@echo "check    fmt, clippy and tests for the server"
	@echo "test     tests only"
	@echo "run      run the server locally on 127.0.0.1:8090 with data in ./server/.data"
	@echo "image    build the container image ($(IMAGE))"

check:
	cd server && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test

test:
	cd server && cargo test

run:
	cd server && SLUICE_LISTEN=127.0.0.1:8090 SLUICE_DATA_DIR=.data SLUICE_LOG=debug,sqlx=warn cargo run

# --format docker keeps the image's HEALTHCHECK (the OCI format drops it).
image:
	podman build --format docker -t $(IMAGE) server/
