# Sluice + Tailrace developer and deployment tasks.

IMAGE      ?= localhost/sluice-rss:latest
QUADLET_DIR = $(HOME)/.config/containers/systemd
CONFIG_DIR  = $(HOME)/.config/sluice

.PHONY: help check test run image install start stop status logs update

help:
	@echo "check    fmt, clippy and tests for the server"
	@echo "run      run the server locally on 127.0.0.1:8090 with data in ./server/.data"
	@echo "image    build the container image ($(IMAGE))"
	@echo "install  install the Quadlet units and example config (does not start anything)"
	@echo "start    start Sluice (and the tunnel, once tunnel.env has a token)"
	@echo "update   rebuild the image and restart Sluice on it"
	@echo "status / logs / stop"

check:
	cd server && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test

test:
	cd server && cargo test

run:
	cd server && SLUICE_LISTEN=127.0.0.1:8090 SLUICE_DATA_DIR=.data SLUICE_LOG=debug,sqlx=warn cargo run

# --format docker keeps the image's HEALTHCHECK (the OCI format drops it).
image:
	podman build --format docker -t $(IMAGE) server/

install:
	install -d $(QUADLET_DIR) $(CONFIG_DIR)
	install -m 644 deploy/quadlet/sluice.container deploy/quadlet/sluice-data.volume \
		deploy/quadlet/sluice-tunnel.container $(QUADLET_DIR)/
	@test -e $(CONFIG_DIR)/sluice.env || install -m 600 deploy/sluice.env.example $(CONFIG_DIR)/sluice.env
	@test -e $(CONFIG_DIR)/tunnel.env || install -m 600 deploy/tunnel.env.example $(CONFIG_DIR)/tunnel.env
	systemctl --user daemon-reload
	@echo "Installed. Edit $(CONFIG_DIR)/sluice.env, then: make start"

start:
	systemctl --user start sluice.service
	@if grep -q '^TUNNEL_TOKEN=.' $(CONFIG_DIR)/tunnel.env 2>/dev/null; then \
		systemctl --user start sluice-tunnel.service; \
	else echo "No TUNNEL_TOKEN in $(CONFIG_DIR)/tunnel.env yet; tunnel not started."; fi

stop:
	-systemctl --user stop sluice-tunnel.service
	systemctl --user stop sluice.service

status:
	systemctl --user --no-pager status sluice.service sluice-tunnel.service

logs:
	journalctl --user -u sluice.service -u sluice-tunnel.service -f

update: image
	podman auto-update
