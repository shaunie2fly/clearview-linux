vision-sync:
    cd vision && uv sync --group dev

vision-test:
    cd vision && uv run pytest -v

vision-debug:
    cd vision && uv run clearview-vision --debug-stdout

rust-test:
    cargo test --workspace

rust-build:
    cargo build --workspace

build-release:
    cargo build --workspace --release

daemon-run:
    cargo run -p clearview-daemon

ui-run:
    cargo run -p clearview-ui

webext-install:
    cd webext && pnpm install

webext-build:
    cd webext && pnpm typecheck && pnpm build

webext-test:
    cd webext && pnpm test

test-all: rust-test vision-test webext-test

install-user: build-release
    mkdir -p ~/.local/bin ~/.config/systemd/user
    install -m 755 target/release/clearview-daemon ~/.local/bin/clearview-daemon
    install -m 755 target/release/clearview-ui ~/.local/bin/clearview-ui
    printf '#!/bin/sh\nexec uv --directory "%s/vision" run clearview-vision "$@"\n' "$(pwd)" > ~/.local/bin/clearview-vision
    chmod 755 ~/.local/bin/clearview-vision
    install -m 644 packaging/clearview-daemon.service ~/.config/systemd/user/clearview-daemon.service
    install -m 644 packaging/clearview-vision.service ~/.config/systemd/user/clearview-vision.service
    systemctl --user daemon-reload
    @echo "Installed. Enable with: systemctl --user enable --now clearview-daemon clearview-vision"
